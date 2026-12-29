//! `winit` + `egui-wgpu` native GPU desktop application shell for `RDPTab`.
//!
//! Uses Direct3D 12 on Windows, Metal on macOS, and Vulkan on Linux with
//! automatic fallback on GPU-less VMs, uploading `IronRDP` dirty-rect `0x00RRGGBB`
//! frames straight into per-tab `Bgra8Unorm` textures.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use egui::{Color32, CornerRadius, Margin, Rect, RichText, Sense, Stroke, Vec2};
use egui_wgpu::Renderer as EguiWgpuRenderer;
use egui_wgpu::ScreenDescriptor;
use egui_winit::State as EguiWinitState;
use rdptab_core::{
    AuthMode, ChordAction, HostEntry, HostLibrary, ScaleMode, TabId, TabModel, TabStatus,
    TabWorkspace, TransportKind, TrustStore,
};
use rdptab_engine::{
    AutoReconnectResponder, InputOp, PointerBitmap, RemotePointer, SessionConnectConfig,
    SessionCredentials, SessionEvent, SessionHandle, TabInputState, TlsTrustDecision,
    spawn_demo_session, spawn_live_session,
};
use rdptab_gpu::{DesktopBlitCallback, DesktopGpuResources, preferred_backends};
use rdptab_platform::{
    CredentialError, CredentialStore, SecretCredential, SystemTheme, apply_native_window_chrome,
    default_username_hint, detect_system_theme, keyboard_layout, known_certs_path,
    local_computer_name, native_credential_store,
};
use tokio::sync::mpsc;
use tracing::{debug, warn};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::ModifiersState;
use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
use winit::window::{Cursor, CursorIcon, CustomCursor, Fullscreen, Window, WindowAttributes, WindowId};

use crate::dialogs::{AuthDialogOutcome, AuthDialogState, TlsDialogState};
use crate::keymap::{
    LocalModifierTracker, compute_viewport_draw_rect, keyboard_ops, map_local_chord_key,
    modifier_ops, mouse_button_op, wheel_ops, window_pos_to_remote,
};

/// Startup options passed from the CLI to the GUI shell.
#[derive(Debug, Clone, Default)]
pub struct GuiLaunchOptions {
    /// Pre-seeded hosts to open as live RDP tabs on startup.
    pub initial_hosts: Vec<HostEntry>,
    /// Open synthetic offline GPU dirty-rect demo tabs on startup.
    pub demo_tabs: usize,
}

/// Lightweight user event waking the `winit` event loop whenever a background
/// session emits frames, cursor updates, TLS prompts, or status transitions.
#[derive(Debug, Clone, Copy)]
struct UiWake;

/// Runs the native GPU `RDPTab` GUI event loop.
pub fn run_gui(options: GuiLaunchOptions) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("rdptab-io")
        .build()
        .map_err(|e| format!("failed to start Tokio runtime: {e}"))?;

    let event_loop = EventLoop::<UiWake>::with_user_event()
        .build()
        .map_err(|e| format!("failed to create event loop: {e}"))?;
    event_loop.set_control_flow(ControlFlow::Wait);

    let proxy = event_loop.create_proxy();
    let mut app = RdpTabApp::new(runtime, proxy, options);
    event_loop
        .run_app(&mut app)
        .map_err(|e| format!("GUI event loop failed: {e}"))
}

struct GpuState {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface_config: wgpu::SurfaceConfiguration,
    egui_renderer: EguiWgpuRenderer,
    backend_label: String,
    adapter_name: String,
}

impl GpuState {
    fn new(window: &Arc<Window>) -> Result<Self, String> {
        let size = window.inner_size();
        let preferred = preferred_backends();

        // Try native OS-preferred GPU backend first (DX12 / Metal / Vulkan), then fall back.
        let (instance, surface, adapter) = try_create_surface_and_adapter(window, preferred)
            .or_else(|_| try_create_surface_and_adapter(window, wgpu::Backends::all()))?;

        let info = adapter.get_info();
        let backend_label = format!("{:?}", info.backend);
        let adapter_name = info.name.clone();

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("rdptab_device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .map_err(|e| format!("failed to create wgpu device: {e}"))?;

        let caps = surface.get_capabilities(&adapter);
        let surface_format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .or_else(|| caps.formats.first().copied())
            .ok_or_else(|| "surface reported zero supported texture formats".to_owned())?;

        let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
            wgpu::PresentMode::Mailbox
        } else {
            wgpu::PresentMode::Fifo
        };

        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            alpha_mode: caps
                .alpha_modes
                .first()
                .copied()
                .unwrap_or(wgpu::CompositeAlphaMode::Auto),
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
            color_space: wgpu::SurfaceColorSpace::Srgb,
        };
        surface.configure(&device, &surface_config);

        let mut egui_renderer =
            EguiWgpuRenderer::new(&device, surface_format, egui_wgpu::RendererOptions::default());
        egui_renderer
            .callback_resources
            .insert(DesktopGpuResources::new(&device, surface_format));

        let _ = instance;
        Ok(Self {
            surface,
            device,
            queue,
            surface_config,
            egui_renderer,
            backend_label,
            adapter_name,
        })
    }

    fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.surface_config.width = width;
        self.surface_config.height = height;
        self.surface.configure(&self.device, &self.surface_config);
    }
}

fn try_create_surface_and_adapter(
    window: &Arc<Window>,
    backends: wgpu::Backends,
) -> Result<(wgpu::Instance, wgpu::Surface<'static>, wgpu::Adapter), String> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let surface = instance
        .create_surface(Arc::clone(window))
        .map_err(|e| format!("surface creation failed: {e}"))?;

    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: Some(&surface),
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }))
    .or_else(|_| {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(&surface),
            force_fallback_adapter: true,
            apply_limit_buckets: false,
        }))
    })
    .map_err(|e| format!("adapter request failed for {backends:?}: {e}"))?;

    Ok((instance, surface, adapter))
}

struct PendingAutoReconnect {
    attempt: u32,
    max_attempts: u32,
    responder: AutoReconnectResponder,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum SavedCredStatus {
    #[default]
    None,
    Available,
    Used,
}

#[derive(Default, Clone, Copy)]
struct TabAuthMeta {
    kerberos: bool,
    tls: bool,
    saved_cred: SavedCredStatus,
}

#[derive(Default)]
struct PointerFocusState {
    desktop_focused: bool,
    cursor_over_desktop: bool,
    cursor_applied_remote: bool,
    last_pointer_phys: Option<PhysicalPosition<f64>>,
}

struct TabRuntime {
    handle: Option<SessionHandle>,
    input_state: TabInputState,
    remote_size: (u16, u16),
    pointer: RemotePointer,
    cached_cursor: Option<CustomCursor>,
    cursor_dirty: bool,
    auth: TabAuthMeta,
    status_note: Option<String>,
    pending_reconnect: Option<PendingAutoReconnect>,
    last_requested_resize: Option<(u16, u16, u32)>,
}

impl Default for TabRuntime {
    fn default() -> Self {
        Self {
            handle: None,
            input_state: TabInputState::new(),
            remote_size: (1280, 720),
            pointer: RemotePointer::Default,
            cached_cursor: None,
            cursor_dirty: false,
            auth: TabAuthMeta::default(),
            status_note: None,
            pending_reconnect: None,
            last_requested_resize: None,
        }
    }
}

struct RdpTabApp {
    runtime: tokio::runtime::Runtime,
    wake_cb: Arc<dyn Fn() + Send + Sync>,
    options: GuiLaunchOptions,
    window: Option<Arc<Window>>,
    gpu: Option<GpuState>,
    egui_ctx: egui::Context,
    egui_winit: Option<EguiWinitState>,
    system_theme: SystemTheme,
    workspace: TabWorkspace,
    library: HostLibrary,
    cred_store: Box<dyn CredentialStore>,
    trust_store: Arc<Mutex<TrustStore>>,
    trust_store_path: Option<PathBuf>,
    sidebar_open: bool,
    quick_connect_input: String,
    search_input: String,
    modifiers: ModifiersState,
    physical_mods: LocalModifierTracker,
    event_tx: mpsc::Sender<SessionEvent>,
    event_rx: mpsc::Receiver<SessionEvent>,
    tab_runtimes: HashMap<TabId, TabRuntime>,
    auth_dialog: Option<AuthDialogState>,
    tls_dialog: Option<TlsDialogState>,
    tls_queue: VecDeque<TlsDialogState>,
    active_draw_rect: Option<Rect>,
    active_avail_rect: Option<Rect>,
    pointer_state: PointerFocusState,
    demo_counter: u32,
}

impl RdpTabApp {
    fn new(
        runtime: tokio::runtime::Runtime,
        proxy: EventLoopProxy<UiWake>,
        options: GuiLaunchOptions,
    ) -> Self {
        let (event_tx, event_rx) = mpsc::channel(512);
        let system_theme = detect_system_theme();
        let egui_ctx = egui::Context::default();
        apply_egui_theme(&egui_ctx, system_theme);

        let mut library = HostLibrary::default();
        for h in &options.initial_hosts {
            library.hosts.push(h.clone());
        }

        let trust_store_path = known_certs_path();
        let trust_store = trust_store_path
            .as_deref()
            .map_or_else(TrustStore::default, |path| {
                TrustStore::load_from_file(path).unwrap_or_else(|err| {
                    warn!(%err, path = %path.display(), "Failed to load known_certs.toml; starting with empty pin store");
                    TrustStore::default()
                })
            });

        let wake_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = proxy.send_event(UiWake);
        });

        Self {
            runtime,
            wake_cb,
            options,
            window: None,
            gpu: None,
            egui_ctx,
            egui_winit: None,
            system_theme,
            workspace: TabWorkspace::new(),
            library,
            cred_store: native_credential_store(),
            trust_store: Arc::new(Mutex::new(trust_store)),
            trust_store_path,
            sidebar_open: true,
            quick_connect_input: String::new(),
            search_input: String::new(),
            modifiers: ModifiersState::empty(),
            physical_mods: LocalModifierTracker::default(),
            event_tx,
            event_rx,
            tab_runtimes: HashMap::new(),
            auth_dialog: None,
            tls_dialog: None,
            tls_queue: VecDeque::new(),
            active_draw_rect: None,
            active_avail_rect: None,
            pointer_state: PointerFocusState::default(),
            demo_counter: 1,
        }
    }

    fn has_modal_open(&self) -> bool {
        self.auth_dialog.is_some() || self.tls_dialog.is_some()
    }

    const fn os_store_supported() -> bool {
        cfg!(windows)
    }

    fn current_initial_desktop_extent(&self) -> (u16, u16, u32) {
        let ppp = self
            .window
            .as_ref()
            .map_or(1.0_f64, |w| w.scale_factor())
            .max(0.5);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let scale_pct = (ppp * 100.0).round().clamp(100.0, 500.0) as u32;

        if let Some(avail) = self.active_avail_rect {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let w = (f64::from(avail.width()) * ppp).round().clamp(640.0, 8192.0) as u16;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let h = (f64::from(avail.height()) * ppp).round().clamp(480.0, 8192.0) as u16;
            return (w & !1, h, scale_pct);
        }

        if let Some(win) = &self.window {
            let sz = win.inner_size();
            let sidebar_px = if self.sidebar_open {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                {
                    (240.0 * ppp) as u32
                }
            } else {
                0
            };
            let w = u16::try_from(sz.width.saturating_sub(sidebar_px).clamp(640, 8192))
                .unwrap_or(1280);
            let h = u16::try_from(sz.height.saturating_sub(76).clamp(480, 8192)).unwrap_or(720);
            return (w & !1, h, scale_pct);
        }

        (1280, 720, scale_pct)
    }

    fn release_active_tab_inputs(&mut self) {
        if let Some(active_id) = self.workspace.active_tab_id()
            && let Some(rt) = self.tab_runtimes.get_mut(&active_id)
            && let Some(handle) = &rt.handle
        {
            handle.release_all_input(&mut rt.input_state);
        }
    }

    fn switch_active_tab(&mut self, id: TabId) {
        if self.workspace.active_tab_id() != Some(id) {
            self.release_active_tab_inputs();
        }
        if self.workspace.activate(id) {
            self.pointer_state.cursor_applied_remote = false;
            if let Some(rt) = self.tab_runtimes.get_mut(&id) {
                rt.cursor_dirty = true;
            }
        }
    }

    fn open_demo_tab(&mut self, name: Option<String>) {
        let n = self.demo_counter;
        self.demo_counter += 1;
        let label = name.unwrap_or_else(|| format!("win-lab-{n:02}.example.invalid"));
        let mut host = HostEntry::from_quick_connect(&label).unwrap_or_else(|| {
            HostEntry::from_quick_connect("win-lab.example.invalid").expect("valid host")
        });
        host.name = format!("Demo-{n:02}");
        self.spawn_tab_with_demo(host, n);
    }

    fn spawn_tab_with_demo(&mut self, host: HostEntry, seed: u32) {
        self.release_active_tab_inputs();
        let tab_id = self.workspace.open_tab(host);
        let handle = spawn_demo_session(
            self.runtime.handle(),
            tab_id,
            seed,
            1280,
            720,
            self.event_tx.clone(),
            Some(Arc::clone(&self.wake_cb)),
        );
        self.tab_runtimes.insert(
            tab_id,
            TabRuntime {
                handle: Some(handle),
                remote_size: (1280, 720),
                ..TabRuntime::default()
            },
        );
    }

    fn open_live_tab(&mut self, host: HostEntry) {
        self.release_active_tab_inputs();
        let tab_id = self.workspace.open_tab(host.clone());
        self.tab_runtimes.insert(tab_id, TabRuntime::default());
        self.initiate_live_connect(tab_id, host, false, None);
    }

    fn initiate_live_connect(
        &mut self,
        tab_id: TabId,
        host: HostEntry,
        force_prompt: bool,
        error_banner: Option<String>,
    ) {
        // Cancel any previous session on this tab before reconnecting.
        if let Some(rt) = self.tab_runtimes.get_mut(&tab_id) {
            if let Some(old) = rt.handle.take() {
                old.disconnect_immediate();
            }
            rt.pending_reconnect = None;
            rt.status_note = None;
            rt.last_requested_resize = None;
        }

        // Windows Hyper-V VMConnect supports passwordless current-user host auth.
        if cfg!(windows)
            && matches!(host.transport, TransportKind::HyperVVmConnect { .. })
            && host.auth == AuthMode::SspiSso
            && !force_prompt
        {
            self.start_live_session(tab_id, &host, None, false);
            return;
        }

        let endpoint = host.endpoint();
        let stored_cred = if host.auth == AuthMode::Prompt {
            None
        } else {
            match self.cred_store.get(&endpoint) {
                Ok(c) => Some(c),
                Err(CredentialError::NotFound | CredentialError::UnsupportedPlatform) => None,
                Err(err) => {
                    warn!(%err, endpoint = %endpoint, "OS credential store lookup failed");
                    None
                }
            }
        };

        let has_saved = stored_cred.is_some();
        if let Some(rt) = self.tab_runtimes.get_mut(&tab_id) {
            rt.auth.saved_cred = if has_saved {
                SavedCredStatus::Available
            } else {
                SavedCredStatus::None
            };
        }
        if !force_prompt
            && let Some(saved) = stored_cred
        {
            let username_matches = host
                .username
                .as_deref()
                .is_none_or(|u| u.eq_ignore_ascii_case(&saved.username));
            if username_matches && !saved.username.is_empty() && !saved.password.is_empty() {
                let creds = SessionCredentials {
                    username: saved.username.clone(),
                    domain: host.domain.clone(),
                    password: saved.password.clone(),
                    gateway_username: None,
                    gateway_password: None,
                };
                self.start_live_session(tab_id, &host, Some(creds), true);
                return;
            }
        }

        // Prompt interactively in zeroized memory.
        if let Some(tab) = self.workspace.tab_mut(tab_id) {
            tab.status = TabStatus::AwaitingCredentials;
        }
        self.pointer_state.desktop_focused = false;
        self.auth_dialog = Some(AuthDialogState::new(
            tab_id,
            host,
            default_username_hint(),
            Self::os_store_supported(),
            self.cred_store.backend_name().to_owned(),
            has_saved,
            error_banner,
        ));
    }

    fn start_live_session(
        &mut self,
        tab_id: TabId,
        host: &HostEntry,
        credentials: Option<SessionCredentials>,
        used_saved_credential: bool,
    ) {
        let (init_w, init_h, scale_pct) = self.current_initial_desktop_extent();
        let connect = SessionConnectConfig {
            host: host.clone(),
            credentials,
            initial_width: init_w,
            initial_height: init_h,
            scale_factor: scale_pct,
            keyboard_layout: keyboard_layout(),
            client_name: local_computer_name(),
            auto_reconnect_attempts: 3,
            trust_store: Arc::clone(&self.trust_store),
            trust_store_path: self.trust_store_path.clone(),
            wake_ui: Some(Arc::clone(&self.wake_cb)),
        };

        if let Some(tab) = self.workspace.tab_mut(tab_id) {
            tab.status = TabStatus::Connecting;
            tab.via_gateway = host.gateway.is_some();
        }

        match spawn_live_session(self.runtime.handle(), tab_id, &connect, self.event_tx.clone()) {
            Ok(handle) => {
                let rt = self.tab_runtimes.entry(tab_id).or_default();
                rt.handle = Some(handle);
                rt.remote_size = (init_w, init_h);
                if used_saved_credential {
                    rt.auth.saved_cred = SavedCredStatus::Used;
                }
                rt.status_note = Some("Handshaking…".to_owned());
                self.pointer_state.desktop_focused = true;
            }
            Err(err) => {
                if let Some(tab) = self.workspace.tab_mut(tab_id) {
                    tab.status = TabStatus::Failed {
                        error: err.to_string(),
                    };
                }
            }
        }
    }

    fn close_tab(&mut self, id: TabId) {
        if let Some(mut rt) = self.tab_runtimes.remove(&id) {
            rt.pending_reconnect = None;
            if let Some(handle) = rt.handle.take() {
                handle.disconnect_immediate();
            }
        }
        if self.auth_dialog.as_ref().is_some_and(|d| d.tab_id == id) {
            self.auth_dialog = None;
        }
        if self.tls_dialog.as_ref().is_some_and(|d| d.tab_id == id) {
            self.tls_dialog = None;
            self.promote_next_tls_dialog();
        }
        self.tls_queue.retain(|d| d.tab_id != id);

        self.workspace.close_tab(id);
        if let Some(gpu) = self.gpu.as_mut()
            && let Some(res) = gpu
                .egui_renderer
                .callback_resources
                .get_mut::<DesktopGpuResources>()
        {
            res.remove_tab(id.0);
        }
        self.restore_local_cursor();
    }

    fn shutdown_all_sessions(&mut self) {
        self.tls_dialog = None;
        self.tls_queue.clear();
        self.auth_dialog = None;
        for (_, mut rt) in self.tab_runtimes.drain() {
            rt.pending_reconnect = None;
            if let Some(handle) = rt.handle.take() {
                handle.disconnect_immediate();
            }
        }
    }

    fn promote_next_tls_dialog(&mut self) {
        if self.tls_dialog.is_none() {
            self.tls_dialog = self.tls_queue.pop_front();
        }
    }

    fn drain_session_events(&mut self) {
        let mut processed = 0usize;
        while processed < 64 {
            let Ok(ev) = self.event_rx.try_recv() else {
                break;
            };
            processed += 1;
            self.handle_session_event(ev);
        }
    }

    #[allow(clippy::too_many_lines)]
    fn handle_session_event(&mut self, ev: SessionEvent) {
        match ev {
            SessionEvent::AuthInfo {
                tab_id,
                certificate,
                kerberos,
            } => {
                if let Some(rt) = self.tab_runtimes.get_mut(&tab_id) {
                    rt.auth.tls = certificate;
                    rt.auth.kerberos = kerberos;
                }
            }
            SessionEvent::Connected {
                tab_id,
                width,
                height,
            } => {
                if let Some(rt) = self.tab_runtimes.get_mut(&tab_id) {
                    rt.remote_size = (width, height);
                    rt.status_note = None;
                    rt.pending_reconnect = None;
                }
                if let Some(tab) = self.workspace.tab_mut(tab_id) {
                    tab.status = TabStatus::Live {
                        width,
                        height,
                        rtt_ms: None,
                    };
                }
            }
            SessionEvent::DesktopSizeChanged {
                tab_id,
                width,
                height,
            } => {
                if let Some(rt) = self.tab_runtimes.get_mut(&tab_id) {
                    rt.remote_size = (width, height);
                }
                if let Some(tab) = self.workspace.tab_mut(tab_id)
                    && let TabStatus::Live { rtt_ms, .. } = tab.status
                {
                    tab.status = TabStatus::Live {
                        width,
                        height,
                        rtt_ms,
                    };
                }
            }
            SessionEvent::Frame { tab_id, update } => {
                let fw = update.full_width.get();
                let fh = update.full_height.get();
                if let Some(rt) = self.tab_runtimes.get_mut(&tab_id) {
                    rt.remote_size = (fw, fh);
                }
                if let Some(gpu) = self.gpu.as_mut()
                    && let Some(res) = gpu
                        .egui_renderer
                        .callback_resources
                        .get_mut::<DesktopGpuResources>()
                    && let (Some(rw), Some(rh)) = (update.region.width(), update.region.height())
                {
                    res.upload_dirty_rect(
                        &gpu.device,
                        &gpu.queue,
                        tab_id.0,
                        u32::from(fw),
                        u32::from(fh),
                        u32::from(update.region.left),
                        u32::from(update.region.top),
                        u32::from(rw),
                        u32::from(rh),
                        &update.pixels,
                    );
                }
            }
            SessionEvent::Pointer { tab_id, pointer } => {
                if let Some(rt) = self.tab_runtimes.get_mut(&tab_id) {
                    rt.pointer = pointer;
                    rt.cached_cursor = None;
                    rt.cursor_dirty = true;
                }
            }
            SessionEvent::PointerPosition { tab_id, x, y } => {
                if self.workspace.active_tab_id() == Some(tab_id)
                    && !self.workspace.tab_wall_open
                    && !self.has_modal_open()
                    && let (Some(win), Some(draw_rect), Some(rt)) = (
                        &self.window,
                        self.active_draw_rect,
                        self.tab_runtimes.get(&tab_id),
                    )
                {
                    let rw = f64::from(rt.remote_size.0.max(1));
                    let rh = f64::from(rt.remote_size.1.max(1));
                    let ppp = win.scale_factor().max(0.5);
                    let lx = f64::from(draw_rect.left())
                        + (f64::from(x) / rw) * f64::from(draw_rect.width());
                    let ly = f64::from(draw_rect.top())
                        + (f64::from(y) / rh) * f64::from(draw_rect.height());
                    let _ = win.set_cursor_position(PhysicalPosition::new(lx * ppp, ly * ppp));
                }
            }
            SessionEvent::NetworkStats {
                tab_id,
                rtt_ms,
                bandwidth_kbps: _,
            } => {
                if let Some(tab) = self.workspace.tab_mut(tab_id)
                    && let TabStatus::Live { width, height, .. } = tab.status
                {
                    tab.status = TabStatus::Live {
                        width,
                        height,
                        rtt_ms: Some(rtt_ms),
                    };
                }
            }
            SessionEvent::GatewayStatus {
                tab_id,
                via_gateway,
            } => {
                if let Some(tab) = self.workspace.tab_mut(tab_id) {
                    tab.via_gateway = via_gateway;
                }
            }
            SessionEvent::TlsCertPrompt {
                tab_id,
                prompt,
                responder,
            } => {
                if let Some(tab) = self.workspace.tab_mut(tab_id) {
                    tab.status = TabStatus::AwaitingTlsTrust;
                }
                self.release_active_tab_inputs();
                self.pointer_state.desktop_focused = false;
                let dlg = TlsDialogState::new(tab_id, prompt, responder);
                if self.tls_dialog.is_none() {
                    self.tls_dialog = Some(dlg);
                } else {
                    self.tls_queue.push_back(dlg);
                }
            }
            SessionEvent::AutoReconnecting {
                tab_id,
                attempt,
                max_attempts,
                responder,
            } => {
                if let Some(tab) = self.workspace.tab_mut(tab_id) {
                    tab.status = TabStatus::Reconnecting { attempt };
                }
                if let Some(rt) = self.tab_runtimes.get_mut(&tab_id) {
                    rt.pending_reconnect = Some(PendingAutoReconnect {
                        attempt,
                        max_attempts,
                        responder,
                    });
                }
            }
            SessionEvent::AutoReconnected { tab_id } => {
                let (w, h) = self
                    .tab_runtimes
                    .get_mut(&tab_id)
                    .map_or((1280, 720), |rt| {
                        rt.pending_reconnect = None;
                        rt.status_note = None;
                        rt.remote_size
                    });
                if let Some(tab) = self.workspace.tab_mut(tab_id) {
                    tab.status = TabStatus::Live {
                        width: w,
                        height: h,
                        rtt_ms: None,
                    };
                }
            }
            SessionEvent::LogonError { tab_id, message } => {
                if let Some(rt) = self.tab_runtimes.get_mut(&tab_id) {
                    rt.status_note = Some(message);
                }
            }
            SessionEvent::ServerStatus {
                tab_id,
                description,
            } => {
                if let Some(rt) = self.tab_runtimes.get_mut(&tab_id) {
                    rt.status_note = Some(description);
                }
            }
            SessionEvent::Disconnected { tab_id, reason } => {
                if let Some(rt) = self.tab_runtimes.get_mut(&tab_id) {
                    rt.handle = None;
                    rt.pending_reconnect = None;
                }
                if let Some(tab) = self.workspace.tab_mut(tab_id) {
                    tab.status = TabStatus::Disconnected { reason };
                }
            }
            SessionEvent::Failed {
                tab_id,
                error,
                auth_error,
            } => {
                let used_saved = self
                    .tab_runtimes
                    .get_mut(&tab_id)
                    .is_some_and(|rt| {
                        rt.handle = None;
                        rt.pending_reconnect = None;
                        rt.auth.saved_cred == SavedCredStatus::Used
                    });
                let host_opt = self.workspace.tab(tab_id).map(|t| t.host.clone());
                if let Some(tab) = self.workspace.tab_mut(tab_id) {
                    tab.status = TabStatus::Failed {
                        error: error.clone(),
                    };
                }
                if auth_error
                    && self.auth_dialog.is_none()
                    && let Some(host) = host_opt
                {
                    let banner = if used_saved {
                        format!("Saved credentials were rejected: {error}")
                    } else {
                        format!("Authentication failed: {error}")
                    };
                    self.initiate_live_connect(tab_id, host, true, Some(banner));
                }
            }
        }
    }

    fn handle_chord(&mut self, action: ChordAction) {
        match action {
            ChordAction::ToggleKeyboardGrab => {
                self.workspace.keyboard_grabbed = !self.workspace.keyboard_grabbed;
            }
            ChordAction::PreviousTab => {
                self.release_active_tab_inputs();
                self.workspace.cycle_tab(-1);
                self.pointer_state.cursor_applied_remote = false;
            }
            ChordAction::NextTab => {
                self.release_active_tab_inputs();
                self.workspace.cycle_tab(1);
                self.pointer_state.cursor_applied_remote = false;
            }
            ChordAction::SelectTabIndex(idx) => {
                if let Some(tab) = self.workspace.tabs().get(idx) {
                    let id = tab.id;
                    self.switch_active_tab(id);
                }
            }
            ChordAction::ToggleTabWall => {
                self.release_active_tab_inputs();
                self.workspace.tab_wall_open = !self.workspace.tab_wall_open;
                self.restore_local_cursor();
            }
            ChordAction::ToggleFullscreen => {
                self.workspace.fullscreen = !self.workspace.fullscreen;
                if let Some(win) = &self.window {
                    win.set_fullscreen(
                        self.workspace
                            .fullscreen
                            .then_some(Fullscreen::Borderless(None)),
                    );
                }
            }
            ChordAction::OpenQuickSwitcher => {
                self.release_active_tab_inputs();
                self.pointer_state.desktop_focused = false;
                self.sidebar_open = true;
            }
        }
    }

    fn restore_local_cursor(&mut self) {
        if self.pointer_state.cursor_applied_remote
            && let Some(win) = &self.window
        {
            win.set_cursor(Cursor::from(CursorIcon::Default));
            win.set_cursor_visible(true);
            self.pointer_state.cursor_applied_remote = false;
        }
    }

    fn sync_remote_cursor(&mut self, event_loop: &ActiveEventLoop) {
        let should_apply = self.pointer_state.cursor_over_desktop
            && !self.workspace.tab_wall_open
            && !self.has_modal_open();

        if !should_apply {
            self.restore_local_cursor();
            return;
        }

        let Some(active_id) = self.workspace.active_tab_id() else {
            self.restore_local_cursor();
            return;
        };
        let Some(win) = &self.window else {
            return;
        };
        let Some(rt) = self.tab_runtimes.get_mut(&active_id) else {
            self.restore_local_cursor();
            return;
        };

        if self.pointer_state.cursor_applied_remote && !rt.cursor_dirty {
            return;
        }

        match &rt.pointer {
            RemotePointer::Default => {
                win.set_cursor(Cursor::from(CursorIcon::Default));
                win.set_cursor_visible(true);
            }
            RemotePointer::Hidden => {
                win.set_cursor_visible(false);
            }
            RemotePointer::Bitmap(bmp) => {
                if rt.cached_cursor.is_none() {
                    rt.cached_cursor = build_winit_custom_cursor(event_loop, bmp);
                }
                if let Some(custom) = &rt.cached_cursor {
                    win.set_cursor(Cursor::from(custom.clone()));
                    win.set_cursor_visible(true);
                } else {
                    win.set_cursor(Cursor::from(CursorIcon::Default));
                    win.set_cursor_visible(true);
                }
            }
        }
        rt.cursor_dirty = false;
        self.pointer_state.cursor_applied_remote = true;
    }

    fn maybe_request_dynamic_resize(&mut self) {
        let Some(active_id) = self.workspace.active_tab_id() else {
            return;
        };
        if self.workspace.tab_wall_open {
            return;
        }
        let Some(tab) = self.workspace.tab(active_id) else {
            return;
        };
        if tab.scale_mode != ScaleMode::FitResize || !matches!(tab.status, TabStatus::Live { .. }) {
            return;
        }
        let (Some(avail), Some(win)) = (self.active_avail_rect, &self.window) else {
            return;
        };
        let ppp = win.scale_factor().max(0.5);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let phys_w = (f64::from(avail.width()) * ppp).round().clamp(200.0, 8192.0) as u16 & !1;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let phys_h = (f64::from(avail.height()) * ppp).round().clamp(200.0, 8192.0) as u16;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let scale_pct = (ppp * 100.0).round().clamp(100.0, 500.0) as u32;

        if let Some(rt) = self.tab_runtimes.get_mut(&active_id)
            && rt.last_requested_resize != Some((phys_w, phys_h, scale_pct))
            && (rt.remote_size.0 != phys_w || rt.remote_size.1 != phys_h)
            && let Some(handle) = &rt.handle
        {
            rt.last_requested_resize = Some((phys_w, phys_h, scale_pct));
            handle.request_resize(phys_w, phys_h, scale_pct);
        }
    }

    fn apply_auth_dialog_outcome(&mut self, outcome: AuthDialogOutcome) {
        match outcome {
            AuthDialogOutcome::Submit(submission) => {
                let crate::dialogs::AuthSubmission {
                    tab_id,
                    host,
                    credentials,
                    remember,
                } = *submission;
                self.auth_dialog = None;
                let mut saved_ok = false;
                if remember {
                    let secret = SecretCredential {
                        username: credentials.username.clone(),
                        password: credentials.password.clone(),
                    };
                    if let Err(err) = self.cred_store.set(&host.endpoint(), &secret) {
                        warn!(%err, endpoint = %host.endpoint(), "Failed to persist credentials to OS store");
                    } else {
                        saved_ok = true;
                    }
                }
                self.start_live_session(tab_id, &host, Some(credentials), saved_ok);
            }
            AuthDialogOutcome::ForgetSaved { endpoint } => {
                if let Err(err) = self.cred_store.delete(&endpoint) {
                    debug!(%err, %endpoint, "Unable to delete credential from OS store");
                }
                self.clear_saved_cred_flag_for_endpoint(&endpoint);
            }
            AuthDialogOutcome::Cancel { tab_id } => {
                self.auth_dialog = None;
                if let Some(tab) = self.workspace.tab_mut(tab_id) {
                    tab.status = TabStatus::Disconnected {
                        reason: "Sign-in cancelled".to_owned(),
                    };
                }
            }
        }
    }

    fn apply_ui_actions(&mut self, actions: UiFrameActions) {
        if let Some(id) = actions.activate_tab {
            self.switch_active_tab(id);
        }
        if let Some(id) = actions.close_tab {
            self.close_tab(id);
        }
        if actions.open_demo {
            self.open_demo_tab(None);
        }
        if let Some(host) = actions.connect_host {
            self.open_live_tab(host);
        }
        if let Some((tab_id, mode)) = actions.set_scale_mode
            && let Some(tab) = self.workspace.tab_mut(tab_id)
        {
            tab.scale_mode = mode;
            if let Some(rt) = self.tab_runtimes.get_mut(&tab_id) {
                rt.last_requested_resize = None;
            }
        }
        if let Some(tab_id) = actions.send_ctrl_alt_del
            && let Some(rt) = self.tab_runtimes.get(&tab_id)
            && let Some(handle) = &rt.handle
        {
            let _ = handle.send_ctrl_alt_del();
        }
        if let Some((tab_id, force_prompt)) = actions.reconnect_tab
            && let Some(host) = self.workspace.tab(tab_id).map(|t| t.host.clone())
        {
            self.initiate_live_connect(tab_id, host, force_prompt, None);
        }
        if let Some(endpoint) = actions.forget_creds {
            let _ = self.cred_store.delete(&endpoint);
            self.clear_saved_cred_flag_for_endpoint(&endpoint);
        }
        if let Some((tab_id, proceed)) = actions.auto_reconnect_decision
            && let Some(rt) = self.tab_runtimes.get_mut(&tab_id)
            && let Some(pending) = rt.pending_reconnect.take()
        {
            if proceed {
                pending.responder.allow();
            } else {
                pending.responder.cancel();
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn render_frame(&mut self, event_loop: &ActiveEventLoop) {
        self.drain_session_events();

        let (Some(window), Some(gpu), Some(egui_winit)) = (
            self.window.clone(),
            self.gpu.as_mut(),
            self.egui_winit.as_mut(),
        ) else {
            return;
        };

        let raw_input = egui_winit.take_egui_input(&window);
        let backend_label = gpu.backend_label.clone();
        let adapter_name = gpu.adapter_name.clone();
        let mut actions = UiFrameActions::default();
        let mut auth_outcome = None;
        let mut tls_decision = None;
        let mut new_draw_rect = None;
        let mut new_avail_rect = None;

        #[allow(clippy::cast_possible_truncation)]
        let ppp = window.scale_factor() as f32;

        let active_meta = self.workspace.active_tab_id().and_then(|id| {
            let tab = self.workspace.tab(id)?;
            let rt = self.tab_runtimes.get(&id);
            Some(ActiveTabViewMeta {
                tab: tab.clone(),
                remote_size: rt.map_or((1280, 720), |r| r.remote_size),
                is_live_session: rt.and_then(|r| r.handle.as_ref()).is_some_and(SessionHandle::is_live),
                auth: rt.map_or_else(TabAuthMeta::default, |r| r.auth),
                status_note: rt.and_then(|r| r.status_note.clone()),
                pending_reconnect: rt
                    .and_then(|r| r.pending_reconnect.as_ref())
                    .map(|p| (p.attempt, p.max_attempts)),
                has_saved_creds: rt.is_some_and(|r| r.auth.saved_cred != SavedCredStatus::None),
            })
        });

        let full_output = self.egui_ctx.run_ui(raw_input, |root_ui| {
            render_tab_strip(
                root_ui,
                &mut self.sidebar_open,
                &mut self.workspace,
                &backend_label,
                &adapter_name,
                &mut actions,
            );

            if !self.workspace.fullscreen
                && !self.workspace.tab_wall_open
                && let Some(meta) = &active_meta
            {
                render_session_toolbar(root_ui, meta, &mut self.workspace.keyboard_grabbed, &mut actions);
            }

            if self.sidebar_open && !self.workspace.fullscreen {
                render_sidebar(
                    root_ui,
                    &self.library,
                    &mut self.quick_connect_input,
                    &mut self.search_input,
                    &mut actions,
                );
            }

            let (avail, draw) = render_central_area(
                root_ui,
                &self.workspace,
                active_meta.as_ref(),
                ppp,
                &backend_label,
                &adapter_name,
                &mut actions,
            );
            new_avail_rect = avail;
            new_draw_rect = draw;

            if let Some(auth) = self.auth_dialog.as_mut() {
                auth_outcome = auth.show(root_ui.ctx());
            }
            if let Some(tls) = self.tls_dialog.as_mut() {
                tls_decision = tls.show(root_ui.ctx());
            }
        });

        self.active_avail_rect = new_avail_rect;
        self.active_draw_rect = new_draw_rect;

        let egui::FullOutput {
            platform_output,
            textures_delta,
            shapes,
            pixels_per_point,
            viewport_output,
        } = full_output;

        // Avoid letting egui override our custom remote RDP cursor while hovering the desktop.
        let mut filtered_platform = platform_output;
        let modal_open = self.auth_dialog.is_some() || self.tls_dialog.is_some();
        if self.pointer_state.cursor_over_desktop && !modal_open && !self.workspace.tab_wall_open {
            filtered_platform.cursor_icon = egui::CursorIcon::Default;
        }
        egui_winit.handle_platform_output(&window, filtered_platform);
        submit_egui_frame(
            &window,
            gpu,
            &self.egui_ctx,
            shapes,
            pixels_per_point,
            textures_delta,
        );

        // Schedule next wake only if egui requested an animation/cursor-blink repaint.
        if let Some(root_vp) = viewport_output.get(&egui::ViewportId::ROOT) {
            if root_vp.repaint_delay.is_zero() {
                window.request_redraw();
            } else if let Some(deadline) = std::time::Instant::now().checked_add(root_vp.repaint_delay) {
                event_loop.set_control_flow(ControlFlow::WaitUntil(deadline));
            } else {
                event_loop.set_control_flow(ControlFlow::Wait);
            }
        }

        if let Some(outcome) = auth_outcome {
            self.apply_auth_dialog_outcome(outcome);
            window.request_redraw();
        }
        if let Some(decision) = tls_decision {
            if let Some(dlg) = self.tls_dialog.take()
                && let Some(tab) = self.workspace.tab_mut(dlg.tab_id)
            {
                tab.status = match decision {
                    TlsTrustDecision::TrustAndPin | TlsTrustDecision::TrustOnce => {
                        TabStatus::Connecting
                    }
                    TlsTrustDecision::Reject => TabStatus::Failed {
                        error: "Server TLS certificate rejected by user".to_owned(),
                    },
                };
            }
            self.promote_next_tls_dialog();
            window.request_redraw();
        }

        self.apply_ui_actions(actions);
        self.maybe_request_dynamic_resize();
        self.sync_remote_cursor(event_loop);
    }

    fn active_live_tab_id(&self) -> Option<TabId> {
        if self.workspace.tab_wall_open || self.has_modal_open() {
            return None;
        }
        let id = self.workspace.active_tab_id()?;
        let tab = self.workspace.tab(id)?;
        matches!(tab.status, TabStatus::Live { .. }).then_some(id)
    }

    fn forward_pointer_move(&mut self, position: PhysicalPosition<f64>) {
        self.pointer_state.last_pointer_phys = Some(position);
        let Some(active_id) = self.active_live_tab_id() else {
            self.pointer_state.cursor_over_desktop = false;
            return;
        };
        let (Some(draw_rect), Some(win)) = (self.active_draw_rect, &self.window) else {
            self.pointer_state.cursor_over_desktop = false;
            return;
        };
        #[allow(clippy::cast_possible_truncation)]
        let ppp = win.scale_factor() as f32;
        let Some(rt) = self.tab_runtimes.get_mut(&active_id) else {
            self.pointer_state.cursor_over_desktop = false;
            return;
        };

        if let Some(remote_pos) = window_pos_to_remote(position, draw_rect, ppp, rt.remote_size) {
            self.pointer_state.cursor_over_desktop = true;
            if let Some(handle) = &rt.handle {
                handle.send_input_ops(&mut rt.input_state, [InputOp::MouseMove(remote_pos)]);
            }
        } else {
            self.pointer_state.cursor_over_desktop = false;
        }
    }

    fn forward_mouse_button(
        &mut self,
        state: ElementState,
        button: winit::event::MouseButton,
    ) -> bool {
        let Some(active_id) = self.active_live_tab_id() else {
            return false;
        };
        let pointer_inside = self.pointer_state.cursor_over_desktop;

        // Clicking outside the remote desktop viewport releases remote keyboard focus.
        if state == ElementState::Pressed && !pointer_inside {
            if self.pointer_state.desktop_focused {
                self.release_active_tab_inputs();
                self.pointer_state.desktop_focused = false;
            }
            return false;
        }

        // Only forward presses that land inside the remote viewport; always forward releases
        // if the remote session holds buttons down so drags never stick.
        if state == ElementState::Pressed && pointer_inside {
            self.pointer_state.desktop_focused = true;
            self.egui_ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
        }

        let Some(op) = mouse_button_op(state, button) else {
            return false;
        };
        if let Some(rt) = self.tab_runtimes.get_mut(&active_id)
            && let Some(handle) = &rt.handle
        {
            handle.send_input_ops(&mut rt.input_state, [op]);
            return pointer_inside;
        }
        false
    }

    fn clear_saved_cred_flag_for_endpoint(&mut self, endpoint: &str) {
        let matching_ids: Vec<TabId> = self
            .workspace
            .tabs()
            .iter()
            .filter(|t| t.host.endpoint().eq_ignore_ascii_case(endpoint))
            .map(|t| t.id)
            .collect();
        for id in matching_ids {
            if let Some(rt) = self.tab_runtimes.get_mut(&id) {
                rt.auth.saved_cred = SavedCredStatus::None;
            }
        }
    }

    fn forward_mouse_wheel(&mut self, delta: winit::event::MouseScrollDelta) -> bool {
        if !self.pointer_state.cursor_over_desktop {
            return false;
        }
        let Some(active_id) = self.active_live_tab_id() else {
            return false;
        };
        let ops = wheel_ops(delta);
        if ops.is_empty() {
            return false;
        }
        if let Some(rt) = self.tab_runtimes.get_mut(&active_id)
            && let Some(handle) = &rt.handle
        {
            handle.send_input_ops(&mut rt.input_state, ops);
            return true;
        }
        false
    }

    fn should_forward_keyboard(&self) -> bool {
        self.pointer_state.desktop_focused
            && self.active_live_tab_id().is_some()
            && !self.egui_ctx.egui_wants_keyboard_input()
    }
}

struct ActiveTabViewMeta {
    tab: TabModel,
    remote_size: (u16, u16),
    is_live_session: bool,
    auth: TabAuthMeta,
    status_note: Option<String>,
    pending_reconnect: Option<(u32, u32)>,
    has_saved_creds: bool,
}

#[derive(Default)]
struct UiFrameActions {
    activate_tab: Option<TabId>,
    close_tab: Option<TabId>,
    open_demo: bool,
    connect_host: Option<HostEntry>,
    set_scale_mode: Option<(TabId, ScaleMode)>,
    send_ctrl_alt_del: Option<TabId>,
    reconnect_tab: Option<(TabId, bool)>,
    forget_creds: Option<String>,
    auto_reconnect_decision: Option<(TabId, bool)>,
}

fn render_tab_strip(
    root_ui: &mut egui::Ui,
    sidebar_open: &mut bool,
    workspace: &mut TabWorkspace,
    backend_label: &str,
    adapter_name: &str,
    actions: &mut UiFrameActions,
) {
    egui::Panel::top("tab_strip")
        .frame(
            egui::Frame::side_top_panel(root_ui.style()).inner_margin(Margin::symmetric(8, 6)),
        )
        .show(root_ui, |ui| {
            ui.horizontal(|ui| {
                if ui
                    .selectable_label(*sidebar_open, "Hosts")
                    .on_hover_text("Toggle host sidebar")
                    .clicked()
                {
                    *sidebar_open = !*sidebar_open;
                }
                if ui
                    .selectable_label(workspace.tab_wall_open, "Tab Wall")
                    .on_hover_text("Live GPU thumbnail grid (Ctrl+Alt+G)")
                    .clicked()
                {
                    workspace.tab_wall_open = !workspace.tab_wall_open;
                }
                ui.separator();

                let active_id = workspace.active_tab_id();
                for tab in workspace.tabs() {
                    let is_active = !workspace.tab_wall_open && active_id == Some(tab.id);
                    let dot_color = match tab.status {
                        TabStatus::Live { .. } => Color32::from_rgb(52, 211, 153),
                        TabStatus::AwaitingCredentials
                        | TabStatus::AwaitingTlsTrust
                        | TabStatus::Connecting
                        | TabStatus::Reconnecting { .. } => Color32::from_rgb(251, 191, 36),
                        TabStatus::Disconnected { .. } => Color32::from_gray(130),
                        TabStatus::Failed { .. } => Color32::from_rgb(248, 113, 113),
                    };

                    egui::Frame::new()
                        .fill(if is_active {
                            Color32::from_rgb(37, 99, 235)
                        } else {
                            Color32::from_gray(38)
                        })
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let (dot_rect, _) =
                                    ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                                ui.painter()
                                    .circle_filled(dot_rect.center(), 4.0, dot_color);
                                if ui
                                    .add(
                                        egui::Label::new(
                                            RichText::new(&tab.host.name).color(Color32::WHITE),
                                        )
                                        .sense(Sense::click()),
                                    )
                                    .clicked()
                                {
                                    actions.activate_tab = Some(tab.id);
                                }
                                if ui.small_button("×").on_hover_text("Close tab").clicked() {
                                    actions.close_tab = Some(tab.id);
                                }
                            });
                        });
                }

                if ui
                    .button("+ Demo Tab")
                    .on_hover_text("Open an offline GPU dirty-rect demo tab")
                    .clicked()
                {
                    actions.open_demo = true;
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("GPU: {backend_label}"))
                            .small()
                            .color(Color32::from_rgb(147, 197, 253)),
                    )
                    .on_hover_text(adapter_name);

                    if workspace.keyboard_grabbed {
                        ui.label(
                            RichText::new("GRAB (Ctrl+Alt+Home)")
                                .small()
                                .color(Color32::from_rgb(251, 191, 36)),
                        );
                    }
                });
            });
        });
}

fn render_session_toolbar(
    root_ui: &mut egui::Ui,
    meta: &ActiveTabViewMeta,
    keyboard_grabbed: &mut bool,
    actions: &mut UiFrameActions,
) {
    let tab_id = meta.tab.id;
    egui::Panel::top("session_toolbar")
        .frame(
            egui::Frame::side_top_panel(root_ui.style())
                .fill(Color32::from_rgb(22, 26, 34))
                .inner_margin(Margin::symmetric(10, 4)),
        )
        .show(root_ui, |ui| {
            ui.horizontal(|ui| {
                let status_text = match &meta.tab.status {
                    TabStatus::AwaitingCredentials => "Awaiting sign-in…".to_owned(),
                    TabStatus::AwaitingTlsTrust => "Awaiting TLS certificate approval…".to_owned(),
                    TabStatus::Connecting => meta
                        .status_note
                        .clone()
                        .unwrap_or_else(|| "Connecting…".to_owned()),
                    TabStatus::Live {
                        width,
                        height,
                        rtt_ms,
                    } => {
                        let mut parts = vec![format!("{width}×{height}")];
                        if let Some(ms) = rtt_ms {
                            parts.push(format!("{ms} ms"));
                        }
                        if meta.auth.kerberos {
                            parts.push("Kerberos".to_owned());
                        } else if meta.auth.tls {
                            parts.push("TLS".to_owned());
                        }
                        if meta.tab.via_gateway {
                            parts.push("Gateway".to_owned());
                        }
                        if !meta.is_live_session {
                            parts.push("Demo".to_owned());
                        }
                        parts.join(" · ")
                    }
                    TabStatus::Reconnecting { attempt } => format!("Reconnecting (attempt {attempt})…"),
                    TabStatus::Disconnected { reason } => format!("Disconnected: {reason}"),
                    TabStatus::Failed { error } => format!("Failed: {error}"),
                };

                ui.label(RichText::new(meta.tab.host.endpoint()).small().strong());
                ui.separator();
                ui.label(RichText::new(status_text).small().weak());

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("Reconnect")
                        .on_hover_text("Reconnect this tab")
                        .clicked()
                    {
                        actions.reconnect_tab = Some((tab_id, false));
                    }
                    if meta.has_saved_creds
                        && ui
                            .small_button("Forget Creds")
                            .on_hover_text("Delete saved credentials from OS credential store")
                            .clicked()
                    {
                        actions.forget_creds = Some(meta.tab.host.endpoint());
                    }
                    if meta.is_live_session
                        && matches!(meta.tab.status, TabStatus::Live { .. })
                        && ui
                            .small_button("Ctrl+Alt+Del")
                            .on_hover_text("Send Ctrl+Alt+Del to remote host")
                            .clicked()
                    {
                        actions.send_ctrl_alt_del = Some(tab_id);
                    }
                    if ui
                        .selectable_label(*keyboard_grabbed, "Grab Keys")
                        .on_hover_text("Capture Alt+Tab / Win for remote host (Ctrl+Alt+Home)")
                        .clicked()
                    {
                        *keyboard_grabbed = !*keyboard_grabbed;
                    }
                    ui.separator();
                    for (label, mode) in [
                        ("1:1", ScaleMode::OneToOne),
                        ("Smart", ScaleMode::SmartScale),
                        ("Fit", ScaleMode::FitResize),
                    ] {
                        if ui
                            .selectable_label(meta.tab.scale_mode == mode, label)
                            .clicked()
                        {
                            actions.set_scale_mode = Some((tab_id, mode));
                        }
                    }
                });
            });
        });
}

fn render_sidebar(
    root_ui: &mut egui::Ui,
    library: &HostLibrary,
    quick_connect_input: &mut String,
    search_input: &mut String,
    actions: &mut UiFrameActions,
) {
    egui::Panel::left("host_sidebar")
        .default_size(240.0)
        .resizable(true)
        .show(root_ui, |ui| {
            ui.heading("RDPTab");
            ui.label(
                RichText::new("Slice 2 · Live IronRDP Sessions")
                    .small()
                    .weak(),
            );
            ui.separator();

            ui.label(RichText::new("Quick Connect (Live RDP)").strong());
            let resp = ui.add(
                egui::TextEdit::singleline(quick_connect_input).hint_text("user@host:3389"),
            );
            let submit = (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                || ui.button("Connect").clicked();
            if submit && let Some(entry) = HostEntry::from_quick_connect(quick_connect_input) {
                actions.connect_host = Some(entry);
                quick_connect_input.clear();
            }

            ui.separator();
            ui.add(egui::TextEdit::singleline(search_input).hint_text("Filter hosts…"));
            ui.add_space(4.0);

            let filtered: Vec<HostEntry> = library
                .search(search_input)
                .into_iter()
                .cloned()
                .collect();
            if filtered.is_empty() {
                ui.label(
                    RichText::new("Enter host[:port] above to connect live, or click + Demo Tab.")
                        .small()
                        .weak(),
                );
            } else {
                for host in filtered {
                    if ui
                        .button(format!("{}  ({})", host.name, host.endpoint()))
                        .clicked()
                    {
                        actions.connect_host = Some(host);
                    }
                }
            }
        });
}

fn render_central_area(
    root_ui: &mut egui::Ui,
    workspace: &TabWorkspace,
    active_meta: Option<&ActiveTabViewMeta>,
    pixels_per_point: f32,
    backend_label: &str,
    adapter_name: &str,
    actions: &mut UiFrameActions,
) -> (Option<Rect>, Option<Rect>) {
    let mut avail_out = None;
    let mut draw_out = None;

    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(Color32::from_rgb(15, 18, 24)))
        .show(root_ui, |ui| {
            if workspace.tabs().is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.vertical_centered(|ui| {
                        ui.heading("Welcome to RDPTab");
                        ui.add_space(6.0);
                        ui.label(format!(
                            "Active GPU backend: {backend_label} ({adapter_name})"
                        ));
                        ui.label(
                            "Live IronRDP engine ready — strict TLS TOFU + zero-swizzle Bgra8Unorm pipeline.",
                        );
                        ui.add_space(10.0);
                        if ui.button("Launch Offline GPU Demo Tab").clicked() {
                            actions.open_demo = true;
                        }
                    });
                });
                return;
            }

            if workspace.tab_wall_open {
                render_tab_wall(ui, workspace, &mut actions.activate_tab);
                return;
            }

            let Some(meta) = active_meta else {
                return;
            };
            let (avail, draw) = render_active_tab_body(ui, meta, pixels_per_point, actions);
            avail_out = avail;
            draw_out = draw;
        });

    (avail_out, draw_out)
}

fn render_auto_reconnect_banner(
    ui: &mut egui::Ui,
    active_id: TabId,
    attempt: u32,
    max_attempts: u32,
    actions: &mut UiFrameActions,
) {
    egui::Frame::new()
        .fill(Color32::from_rgb(120, 53, 15))
        .inner_margin(Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "Session interrupted — auto-reconnect attempt {attempt}/{max_attempts}"
                    ))
                    .color(Color32::WHITE),
                );
                if ui.button("Continue Reconnect").clicked() {
                    actions.auto_reconnect_decision = Some((active_id, true));
                }
                if ui.button("Cancel").clicked() {
                    actions.auto_reconnect_decision = Some((active_id, false));
                }
            });
        });
}

fn render_active_tab_body(
    ui: &mut egui::Ui,
    meta: &ActiveTabViewMeta,
    pixels_per_point: f32,
    actions: &mut UiFrameActions,
) -> (Option<Rect>, Option<Rect>) {
    let active_id = meta.tab.id;

    if let Some((attempt, max_attempts)) = meta.pending_reconnect {
        render_auto_reconnect_banner(ui, active_id, attempt, max_attempts, actions);
    }

    match &meta.tab.status {
        TabStatus::Live { .. } => {
            let avail = ui.available_rect_before_wrap();
            let draw = compute_viewport_draw_rect(
                avail,
                meta.remote_size,
                meta.tab.scale_mode,
                pixels_per_point,
            );
            ui.painter().add(egui_wgpu::Callback::new_paint_callback(
                draw,
                DesktopBlitCallback { tab_id: active_id.0 },
            ));
            (Some(avail), Some(draw))
        }
        TabStatus::Connecting
        | TabStatus::AwaitingCredentials
        | TabStatus::AwaitingTlsTrust
        | TabStatus::Reconnecting { .. } => {
            let avail = ui.available_rect_before_wrap();
            ui.vertical_centered(|ui| {
                ui.add_space(48.0);
                ui.spinner();
                ui.add_space(8.0);
                let label = match &meta.tab.status {
                    TabStatus::AwaitingCredentials => {
                        format!("Waiting for credentials for {}…", meta.tab.host.endpoint())
                    }
                    TabStatus::AwaitingTlsTrust => {
                        format!("Verify TLS certificate for {}…", meta.tab.host.endpoint())
                    }
                    TabStatus::Reconnecting { attempt } => {
                        format!(
                            "Reconnecting to {} (attempt {attempt})…",
                            meta.tab.host.endpoint()
                        )
                    }
                    _ => meta.status_note.clone().unwrap_or_else(|| {
                        format!("Connecting to {}…", meta.tab.host.endpoint())
                    }),
                };
                ui.label(RichText::new(label).strong());
            });
            (Some(avail), None)
        }
        TabStatus::Disconnected { reason } => {
            ui.vertical_centered(|ui| {
                ui.add_space(96.0);
                ui.heading("Session Disconnected");
                ui.add_space(4.0);
                ui.label(RichText::new(reason).weak());
                ui.add_space(10.0);
                if ui.button("Reconnect").clicked() {
                    actions.reconnect_tab = Some((active_id, false));
                }
                ui.add_space(4.0);
                if ui.button("Sign in with different account").clicked() {
                    actions.reconnect_tab = Some((active_id, true));
                }
            });
            (None, None)
        }
        TabStatus::Failed { error } => {
            ui.vertical_centered(|ui| {
                ui.add_space(96.0);
                ui.heading(
                    RichText::new("Connection Failed").color(Color32::from_rgb(248, 113, 113)),
                );
                ui.add_space(6.0);
                ui.label(RichText::new(error).small());
                ui.add_space(10.0);
                if ui.button("Retry").clicked() {
                    actions.reconnect_tab = Some((active_id, false));
                }
                ui.add_space(4.0);
                if ui.button("Change Credentials").clicked() {
                    actions.reconnect_tab = Some((active_id, true));
                }
            });
            (None, None)
        }
    }
}

fn submit_egui_frame(
    window: &Window,
    gpu: &mut GpuState,
    egui_ctx: &egui::Context,
    shapes: Vec<egui::epaint::ClippedShape>,
    pixels_per_point: f32,
    mut textures_delta: egui::TexturesDelta,
) {
    let paint_jobs = egui_ctx.tessellate(shapes, pixels_per_point);
    let screen_descriptor = ScreenDescriptor {
        size_in_pixels: [gpu.surface_config.width, gpu.surface_config.height],
        pixels_per_point,
    };

    for (id, deltas) in textures_delta.set.drain() {
        for delta in &deltas {
            gpu.egui_renderer
                .update_texture(&gpu.device, &gpu.queue, id, delta);
        }
    }

    let surface_texture = match gpu.surface.get_current_texture() {
        wgpu::CurrentSurfaceTexture::Success(tex)
        | wgpu::CurrentSurfaceTexture::Suboptimal(tex) => tex,
        wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
            let sz = window.inner_size();
            gpu.resize(sz.width, sz.height);
            for id in textures_delta.free.drain() {
                gpu.egui_renderer.free_texture(&id);
            }
            textures_delta.clear();
            return;
        }
        wgpu::CurrentSurfaceTexture::Timeout
        | wgpu::CurrentSurfaceTexture::Occluded
        | wgpu::CurrentSurfaceTexture::Validation => {
            for id in textures_delta.free.drain() {
                gpu.egui_renderer.free_texture(&id);
            }
            textures_delta.clear();
            return;
        }
    };

    let view = surface_texture
        .texture
        .create_view(&wgpu::TextureViewDescriptor::default());

    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("rdptab_frame_encoder"),
        });

    let user_cmds = gpu.egui_renderer.update_buffers(
        &gpu.device,
        &gpu.queue,
        &mut encoder,
        &paint_jobs,
        &screen_descriptor,
    );

    {
        let render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("rdptab_egui_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.06,
                        g: 0.07,
                        b: 0.09,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        let mut render_pass = render_pass.forget_lifetime();
        gpu.egui_renderer
            .render(&mut render_pass, &paint_jobs, &screen_descriptor);
    }

    gpu.queue
        .submit(user_cmds.into_iter().chain(std::iter::once(encoder.finish())));
    gpu.queue.present(surface_texture);

    for id in textures_delta.free.drain() {
        gpu.egui_renderer.free_texture(&id);
    }
    textures_delta.clear();
}

fn render_tab_wall(
    ui: &mut egui::Ui,
    workspace: &TabWorkspace,
    activate_tab_req: &mut Option<TabId>,
) {
    let tabs = workspace.tabs();
    let cols_u16: u16 = if tabs.len() <= 1 {
        1
    } else if tabs.len() <= 4 {
        2
    } else {
        3
    };
    let cols = usize::from(cols_u16);
    let column_divisor = f32::from(cols_u16);
    let avail = ui.available_size();
    let pad = 12.0;
    let tile_w = ((avail.x - pad * (column_divisor + 1.0)) / column_divisor).max(200.0);
    let tile_h = (tile_w * 9.0 / 16.0).min(280.0);

    egui::ScrollArea::vertical().show(ui, |ui| {
        ui.add_space(pad);
        egui::Grid::new("tab_wall_grid")
            .spacing(Vec2::splat(pad))
            .show(ui, |ui| {
                for (idx, tab) in tabs.iter().enumerate() {
                    let frame = egui::Frame::new()
                        .fill(Color32::from_gray(28))
                        .stroke(Stroke::new(1.0, Color32::from_gray(64)))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(6));
                    frame.show(ui, |ui| {
                        ui.vertical(|ui| {
                            let (rect, resp) =
                                ui.allocate_exact_size(Vec2::new(tile_w, tile_h), Sense::click());
                            ui.painter().add(egui_wgpu::Callback::new_paint_callback(
                                rect,
                                DesktopBlitCallback { tab_id: tab.id.0 },
                            ));
                            if resp.clicked() {
                                *activate_tab_req = Some(tab.id);
                            }
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&tab.host.name).strong());
                                ui.label(RichText::new(tab.host.endpoint()).small().weak());
                            });
                        });
                    });
                    if (idx + 1) % cols == 0 {
                        ui.end_row();
                    }
                }
            });
    });
}

fn build_winit_custom_cursor(
    event_loop: &ActiveEventLoop,
    bmp: &PointerBitmap,
) -> Option<CustomCursor> {
    if bmp.width == 0 || bmp.height == 0 {
        return None;
    }
    let expected = usize::from(bmp.width).checked_mul(usize::from(bmp.height))?.checked_mul(4)?;
    if bmp.rgba.len() != expected {
        return None;
    }
    let hx = bmp.hotspot_x.min(bmp.width - 1);
    let hy = bmp.hotspot_y.min(bmp.height - 1);
    match CustomCursor::from_rgba(bmp.rgba.clone(), bmp.width, bmp.height, hx, hy) {
        Ok(source) => Some(event_loop.create_custom_cursor(source)),
        Err(err) => {
            debug!(%err, "Ignoring invalid remote custom cursor bitmap");
            None
        }
    }
}

fn apply_egui_theme(ctx: &egui::Context, theme: SystemTheme) {
    match theme {
        SystemTheme::Dark => ctx.set_visuals(egui::Visuals::dark()),
        SystemTheme::Light => ctx.set_visuals(egui::Visuals::light()),
    }
}

impl ApplicationHandler<UiWake> for RdpTabApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = WindowAttributes::default()
            .with_title("RDPTab")
            .with_inner_size(LogicalSize::new(1360.0, 820.0));
        let Ok(window) = event_loop.create_window(attrs) else {
            tracing::error!("failed to create winit window");
            event_loop.exit();
            return;
        };
        let window = Arc::new(window);

        if let Ok(handle) = window.window_handle()
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            apply_native_window_chrome(win32.hwnd.get(), self.system_theme);
        }

        let gpu = match GpuState::new(&window) {
            Ok(g) => g,
            Err(err) => {
                tracing::error!("GPU initialization failed: {err}");
                event_loop.exit();
                return;
            }
        };

        #[allow(clippy::cast_possible_truncation)]
        let native_ppp = window.scale_factor() as f32;
        let egui_winit = EguiWinitState::new(
            self.egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(native_ppp),
            None,
            None,
        );

        self.window = Some(window);
        self.gpu = Some(gpu);
        self.egui_winit = Some(egui_winit);

        let initial_hosts = self.options.initial_hosts.clone();
        for host in initial_hosts {
            self.open_live_tab(host);
        }
        for _ in 0..self.options.demo_tabs {
            self.open_demo_tab(None);
        }
        if let Some(win) = &self.window {
            win.request_redraw();
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: UiWake) {
        if let Some(win) = &self.window {
            win.request_redraw();
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        if self.intercept_remote_input(event_loop, &event) {
            return;
        }

        if let (Some(egui_winit), Some(window)) = (self.egui_winit.as_mut(), self.window.as_ref()) {
            let resp = egui_winit.on_window_event(window, &event);
            if resp.repaint {
                window.request_redraw();
            }
            if resp.consumed {
                return;
            }
        }

        match event {
            WindowEvent::CloseRequested => {
                self.shutdown_all_sessions();
                event_loop.exit();
            }
            WindowEvent::Resized(new_size) => {
                if let Some(gpu) = self.gpu.as_mut() {
                    gpu.resize(new_size.width, new_size.height);
                }
                if let Some(win) = &self.window {
                    win.request_redraw();
                }
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                if let Some(active_id) = self.workspace.active_tab_id()
                    && let Some(rt) = self.tab_runtimes.get_mut(&active_id)
                {
                    rt.last_requested_resize = None;
                }
                if let Some(win) = &self.window {
                    win.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                self.render_frame(event_loop);
            }
            _ => {}
        }
    }
}

impl RdpTabApp {
    /// Handles local escape chords and remote keyboard/pointer forwarding before `egui` sees the event.
    /// Returns `true` when the event was consumed and should not be passed to `egui`.
    fn intercept_remote_input(&mut self, event_loop: &ActiveEventLoop, event: &WindowEvent) -> bool {
        match event {
            WindowEvent::ModifiersChanged(mods) => {
                self.modifiers = mods.state();
                if self.should_forward_keyboard()
                    && let Some(active_id) = self.active_live_tab_id()
                    && let Some(rt) = self.tab_runtimes.get_mut(&active_id)
                    && let Some(handle) = &rt.handle
                {
                    handle.send_input_ops(&mut rt.input_state, modifier_ops(mods.state()));
                }
                false
            }
            WindowEvent::Focused(false) => {
                self.physical_mods.clear();
                self.release_active_tab_inputs();
                self.restore_local_cursor();
                false
            }
            WindowEvent::CursorLeft { .. } => {
                self.pointer_state.cursor_over_desktop = false;
                self.restore_local_cursor();
                false
            }
            WindowEvent::KeyboardInput {
                event: key_ev,
                ..
            } => self.handle_keyboard_input(key_ev),
            WindowEvent::CursorMoved { position, .. } => {
                self.forward_pointer_move(*position);
                self.sync_remote_cursor(event_loop);
                false
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if self.forward_mouse_button(*state, *button) {
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return true;
                }
                false
            }
            WindowEvent::MouseWheel { delta, .. } if self.forward_mouse_wheel(*delta) => true,
            _ => false,
        }
    }

    fn handle_keyboard_input(&mut self, key_ev: &KeyEvent) -> bool {
        self.physical_mods
            .on_physical_key(key_ev.physical_key, key_ev.state);

        if !self.has_modal_open()
            && key_ev.state == ElementState::Pressed
            && !key_ev.repeat
        {
            let mods = self.physical_mods.effective(self.modifiers);
            if let Some(chord_key) = map_local_chord_key(key_ev.physical_key)
                && let Some(action) = self.workspace.resolve_local_chord(mods, chord_key)
            {
                self.handle_chord(action);
                if let Some(win) = &self.window {
                    win.request_redraw();
                }
                return true;
            }
        }

        if self.should_forward_keyboard()
            && let Some(active_id) = self.active_live_tab_id()
        {
            let ops = keyboard_ops(key_ev);
            if !ops.is_empty()
                && let Some(rt) = self.tab_runtimes.get_mut(&active_id)
                && let Some(handle) = &rt.handle
            {
                handle.send_input_ops(&mut rt.input_state, ops);
            }
            return true;
        }
        false
    }
}
