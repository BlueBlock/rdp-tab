//! `winit` + `egui-wgpu` native GPU desktop application shell for `RDPTab`.
//!
//! Uses Direct3D 12 on Windows, Metal on macOS, and Vulkan on Linux with
//! automatic fallback on GPU-less VMs, uploading `IronRDP` dirty-rect `0x00RRGGBB`
//! frames straight into per-tab `Bgra8Unorm` textures.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{Color32, CornerRadius, Margin, Rect, RichText, Sense, Stroke, TextureHandle, Vec2};
use egui_wgpu::Renderer as EguiWgpuRenderer;
use egui_wgpu::ScreenDescriptor;
use egui_winit::State as EguiWinitState;
use rdptab_core::{
    AudioPolicy, AuthMode, ChordAction, ClipboardPolicy, CredentialEntry, HostEntry, HostLibrary,
    MAX_SAVED_SESSION_TABS, MonitorRect, SavedSessionTab, ScaleMode, SwitcherCandidate,
    SwitcherItemKind, TabClipboardPolicy, TabId, TabModel, TabStatus, TabWorkspace, TransportKind,
    TrustStore, WindowPlacement, parse_rdp_bytes,
};
use rdptab_engine::{
    AutoReconnectResponder, ClipboardBridge, ClipboardSyncPolicy, InputOp, PointerBitmap,
    RemotePointer, Scancode, SessionConnectConfig, SessionCredentials, SessionEvent, SessionHandle,
    SharedFolderEntry, TabClipboard, TabInputState, TlsTrustDecision, arbitrate_tab_clipboards,
    spawn_demo_session, spawn_live_session, to_native_sync_policy,
};
use rdptab_gpu::{DesktopBlitCallback, DesktopGpuResources, preferred_backends};
use rdptab_platform::{
    CredentialError, CredentialStore, KeyboardGrabHook, SecretCredential, SingleInstanceServer,
    SystemTheme, apply_native_window_chrome, apply_native_window_icon,
    apply_native_window_shell_properties, bring_window_to_foreground, config_dir,
    default_username_hint, hosts_library_path, keyboard_layout, known_certs_path,
    local_computer_name, named_credential_key, native_credential_store, native_window_placement,
    set_app_user_model_id, window_state_path,
};
use tokio::sync::mpsc;
use tracing::{debug, warn};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::ModifiersState;
#[cfg(windows)]
use winit::platform::windows::{IconExtWindows as _, WindowAttributesExtWindows as _};
use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
use winit::window::{
    Cursor, CursorIcon, CustomCursor, Fullscreen, Icon, Window, WindowAttributes, WindowId,
};

use crate::certs_dialog::{CertsDialogActions, CertsDialogState};
use crate::cred_dialog::{CredEditorDialogState, CredEditorOutcome};
use crate::diagnostics_dialog::{DiagnosticsDialogState, DiagnosticsSnapshot, TabDiagnosticRow};
use crate::dialogs::{AuthDialogOutcome, AuthDialogState, TlsDialogState};
use crate::folders_popover::{FoldersPopoverActions, FoldersPopoverState, render_folders_popover};
use crate::fullscreen_bar::{
    FullscreenBarActions, FullscreenMiniBarState, render_fullscreen_mini_bar,
};
use crate::host_dialog::{HostEditorDialogState, HostEditorOutcome};
use crate::hyperv_ui::HyperVDiscoveryState;
use crate::keymap::{
    LocalModifierTracker, compute_viewport_draw_rect, compute_visible_blit_and_uv,
    is_pixel_exact_match, keyboard_ops, map_local_chord_key, modifier_ops_with_hook,
    mouse_button_op, wheel_ops, window_pos_to_remote_clipped,
};
use crate::settings_dialog::{SettingsContext, SettingsDialogActions, SettingsDialogState};
use crate::sidebar::{SidebarActions, SidebarState, render_sidebar};
use crate::switcher_ui::{QuickSwitcherAction, QuickSwitcherState};
use crate::tab_wall::{TabWallActions, TabWallState, TabWallTileMeta, render_tab_wall};
use crate::ui_theme::{
    UiPalette, apply_rdptab_theme, badge_frame, install_native_fonts, load_brand_icon_texture,
    primary_button, tab_close_button,
};
use crate::update_dialog::{UpdateDialogOutcome, UpdateDialogState, UpdateTopBarBadge};
use crate::watcher::{RdpFolderWatcher, RdpWatchSnapshot};

/// Startup options passed from the CLI to the GUI shell.
#[derive(Debug, Clone, Default)]
pub struct GuiLaunchOptions {
    /// Pre-seeded hosts to open as live RDP tabs on startup.
    pub initial_hosts: Vec<HostEntry>,
    /// Open synthetic offline GPU dirty-rect demo tabs on startup.
    pub demo_tabs: usize,
    /// Skip starting the single-instance IPC listener (used by `--new-window` and `demo`).
    pub skip_single_instance: bool,
}

/// Lightweight user event waking the `winit` event loop whenever a background
/// session emits frames, cursor updates, TLS prompts, or status transitions.
#[derive(Debug, Clone, Copy)]
struct UiWake;

/// Maximum session events drained per pass before yielding back to the OS event loop.
const MAX_EVENTS_PER_DRAIN: usize = 256;

/// Flush staged `wgpu::Queue::write_texture` writes once this many dirty-rect uploads
/// accumulate without a swapchain present (for example while minimized or occluded).
const UNFLUSHED_UPLOAD_FLUSH_THRESHOLD: u32 = 16;

/// Lock-free wake coalescer paired with clear-before-drain (`SeqCst`) so high-FPS
/// multi-tab streams do not flood the OS event loop while never losing a wake.
#[derive(Debug, Default)]
struct WakeCoalescer {
    pending: AtomicBool,
}

impl WakeCoalescer {
    /// Marks a wake pending; returns `true` only on the `false -> true` transition.
    fn request_wake(&self) -> bool {
        !self.pending.swap(true, Ordering::SeqCst)
    }

    /// Clears the pending flag immediately before draining `event_rx`.
    fn begin_drain(&self) {
        self.pending.store(false, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct DrainOutcome {
    processed: usize,
    hit_limit: bool,
}

/// Runs the native GPU `RDPTab` GUI event loop.
pub fn run_gui(options: GuiLaunchOptions) -> Result<(), String> {
    // Must run before creating any window so Windows 11 taskbar grouping/pinning and icons
    // match the Start Menu & Desktop shortcuts' `System.AppUserModel.ID`.
    set_app_user_model_id("BlueBlock.RDPTab");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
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
        .map_err(|e| format!("GUI event loop failed: {e}"))?;
    if let Some(err) = app.fatal_startup_error.take() {
        return Err(err);
    }
    Ok(())
}

struct GpuState {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface_config: wgpu::SurfaceConfiguration,
    max_texture_dim: u32,
    egui_renderer: EguiWgpuRenderer,
    backend_label: String,
    adapter_name: String,
}

impl GpuState {
    fn new(window: &Arc<Window>) -> Result<Self, String> {
        let size = window.inner_size();
        let preferred = preferred_backends();

        // Try native hardware backend first, then all hardware backends, then software
        // fallback adapters (e.g. WARP on Windows) so driver quirks never brick startup.
        let attempts = [
            (preferred, false),
            (wgpu::Backends::all(), false),
            (preferred, true),
            (wgpu::Backends::all(), true),
        ];
        let mut last_err = String::new();
        for (backends, force_fallback) in attempts {
            match init_gpu_surface(window, size, backends, force_fallback) {
                Ok(state) => return Ok(state),
                Err(err) => {
                    warn!(?backends, force_fallback, error = %err, "GPU init attempt failed; trying next fallback");
                    last_err = err;
                }
            }
        }
        Err(last_err)
    }

    fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let (clamped_w, clamped_h) = clamp_surface_extent(width, height, self.max_texture_dim);
        self.surface_config.width = clamped_w;
        self.surface_config.height = clamped_h;
        self.surface.configure(&self.device, &self.surface_config);
    }
}

fn clamp_surface_extent(width: u32, height: u32, max_dim: u32) -> (u32, u32) {
    let limit = max_dim.max(1);
    (width.clamp(1, limit), height.clamp(1, limit))
}

fn select_surface_format(formats: &[wgpu::TextureFormat]) -> Option<wgpu::TextureFormat> {
    // Prefer standard 8-bit SDR swapchain formats before HDR float/10-bit formats so
    // Windows 11 HDR monitors never pick `Rgba16Float` with an `Srgb` color space.
    const PREFERRED: [wgpu::TextureFormat; 4] = [
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureFormat::Bgra8UnormSrgb,
        wgpu::TextureFormat::Rgba8UnormSrgb,
    ];
    for candidate in PREFERRED {
        if formats.contains(&candidate) {
            return Some(candidate);
        }
    }
    formats
        .iter()
        .copied()
        .find(|f| !f.is_srgb())
        .or_else(|| formats.first().copied())
}

fn init_gpu_surface(
    window: &Arc<Window>,
    size: winit::dpi::PhysicalSize<u32>,
    backends: wgpu::Backends,
    force_fallback: bool,
) -> Result<GpuState, String> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        flags: wgpu::InstanceFlags::empty(),
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let surface = instance
        .create_surface(Arc::clone(window))
        .map_err(|e| format!("surface creation failed: {e}"))?;

    let power_preference = if force_fallback {
        wgpu::PowerPreference::LowPower
    } else {
        // `None` selects the OS's already-active primary desktop display GPU directly
        // without dual-GPU probing delay on hybrid/multi-GPU machines.
        wgpu::PowerPreference::None
    };
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference,
        compatible_surface: Some(&surface),
        force_fallback_adapter: force_fallback,
        apply_limit_buckets: false,
    }))
    .map_err(|e| {
        format!("adapter request failed for {backends:?} (fallback={force_fallback}): {e}")
    })?;

    let info = adapter.get_info();
    let backend_label = format!("{:?}", info.backend);
    let adapter_name = info.name.clone();

    // Start from `downlevel_defaults()` for broad compatibility, but adopt the adapter's
    // real texture/surface resolution limits (e.g. 16384px on DX12/Metal/Vulkan) so 4K/8K
    // and HiDPI displays never hit the 2048px downlevel cap in `Surface::configure`.
    let required_limits = wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits());

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("rdptab_device"),
        required_features: wgpu::Features::empty(),
        required_limits,
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
        experimental_features: wgpu::ExperimentalFeatures::disabled(),
    }))
    .map_err(|e| format!("failed to create wgpu device on {adapter_name}: {e}"))?;

    let max_texture_dim = device.limits().max_texture_dimension_2d.max(1);
    let caps = surface.get_capabilities(&adapter);
    let surface_format = select_surface_format(&caps.formats)
        .ok_or_else(|| "surface reported zero supported texture formats".to_owned())?;

    let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
        wgpu::PresentMode::Mailbox
    } else {
        wgpu::PresentMode::Fifo
    };

    let (width, height) = clamp_surface_extent(size.width, size.height, max_texture_dim);
    let surface_config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: surface_format,
        width,
        height,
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

    let mut egui_renderer = EguiWgpuRenderer::new(
        &device,
        surface_format,
        egui_wgpu::RendererOptions::default(),
    );
    egui_renderer
        .callback_resources
        .insert(DesktopGpuResources::new(&device, surface_format));

    let _ = instance;
    Ok(GpuState {
        surface,
        device,
        queue,
        surface_config,
        max_texture_dim,
        egui_renderer,
        backend_label,
        adapter_name,
    })
}

struct PendingAutoReconnect {
    attempt: u32,
    max_attempts: u32,
    auto_proceed_at: Instant,
    responder: AutoReconnectResponder,
}

#[derive(Clone, Copy)]
struct PendingReconnectView {
    attempt: u32,
    max_attempts: u32,
    remaining_secs: u64,
}

const fn auto_reconnect_backoff(attempt: u32) -> Duration {
    if attempt <= 1 {
        Duration::from_secs(3)
    } else {
        Duration::from_secs(5)
    }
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
    clipboard: Option<TabClipboard>,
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
            clipboard: None,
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

#[allow(clippy::struct_excessive_bools)]
struct RdpTabApp {
    runtime: tokio::runtime::Runtime,
    wake_coalescer: Arc<WakeCoalescer>,
    wake_cb: Arc<dyn Fn() + Send + Sync>,
    options: GuiLaunchOptions,
    window: Option<Arc<Window>>,
    gpu: Option<GpuState>,
    egui_ctx: egui::Context,
    brand_icon: TextureHandle,
    egui_winit: Option<EguiWinitState>,
    system_theme: SystemTheme,
    workspace: TabWorkspace,
    library: HostLibrary,
    library_path: Option<PathBuf>,
    library_corrupt_backup_pending: bool,
    rdp_watcher: RdpFolderWatcher,
    rdp_snapshot: RdpWatchSnapshot,
    cred_store: Box<dyn CredentialStore>,
    trust_store: Arc<Mutex<TrustStore>>,
    trust_store_path: Option<PathBuf>,
    sidebar_open: bool,
    sidebar_state: SidebarState,
    modifiers: ModifiersState,
    physical_mods: LocalModifierTracker,
    event_tx: mpsc::Sender<SessionEvent>,
    event_rx: mpsc::Receiver<SessionEvent>,
    tab_runtimes: HashMap<TabId, TabRuntime>,
    auth_dialog: Option<AuthDialogState>,
    tls_dialog: Option<TlsDialogState>,
    tls_queue: VecDeque<TlsDialogState>,
    host_dialog: Option<HostEditorDialogState>,
    cred_dialog: Option<CredEditorDialogState>,
    quick_switcher: Option<QuickSwitcherState>,
    update_dialog: UpdateDialogState,
    settings_dialog: SettingsDialogState,
    certs_dialog: CertsDialogState,
    diagnostics_dialog: DiagnosticsDialogState,
    confirm_close_open: bool,
    auto_grabbed_for_fullscreen: bool,
    startup_restore_done: bool,
    folders_popover: FoldersPopoverState,
    hyperv_state: HyperVDiscoveryState,
    tab_wall_state: TabWallState,
    fullscreen_bar: FullscreenMiniBarState,
    active_draw_rect: Option<Rect>,
    active_avail_rect: Option<Rect>,
    pointer_state: PointerFocusState,
    window_focused: bool,
    hook_win_down: u8,
    keyboard_hook: KeyboardGrabHook,
    single_instance: Option<SingleInstanceServer>,
    unflushed_frame_uploads: u32,
    demo_counter: u32,
    fatal_startup_error: Option<String>,
    window_state_path: Option<PathBuf>,
    saved_window_placement: Option<WindowPlacement>,
    window_placement: WindowPlacement,
}

impl RdpTabApp {
    fn open_add_host_modal(&mut self, prefill: Option<&HostEntry>) {
        self.release_active_tab_inputs();
        self.restore_local_cursor();
        self.pointer_state.desktop_focused = false;
        let folders = self.library.all_folders();
        let creds = self.library.credentials.clone();
        self.host_dialog = Some(HostEditorDialogState::new_add(prefill, folders, creds));
    }

    fn open_add_credential_modal(&mut self) {
        self.release_active_tab_inputs();
        self.restore_local_cursor();
        self.pointer_state.desktop_focused = false;
        self.cred_dialog = Some(CredEditorDialogState::new_add(
            Self::os_store_supported(),
            self.cred_store.backend_name().to_owned(),
        ));
    }

    #[allow(clippy::too_many_lines)]
    fn new(
        runtime: tokio::runtime::Runtime,
        proxy: EventLoopProxy<UiWake>,
        options: GuiLaunchOptions,
    ) -> Self {
        let (event_tx, event_rx) = mpsc::channel(512);
        let window_state_file = window_state_path();
        let saved_window_placement = load_saved_window_placement(window_state_file.as_deref());
        let initial_sidebar_open = saved_window_placement
            .as_ref()
            .is_none_or(|p| p.sidebar_open);
        let initial_placement = saved_window_placement.clone().unwrap_or_default();
        // Dark Mode is always the default unless the user explicitly toggled to Light Mode.
        let system_theme = if initial_placement.dark_mode {
            SystemTheme::Dark
        } else {
            SystemTheme::Light
        };

        let egui_ctx = egui::Context::default();
        install_native_fonts(&egui_ctx);
        apply_rdptab_theme(&egui_ctx, system_theme);
        let brand_icon = load_brand_icon_texture(&egui_ctx);

        let library_path = hosts_library_path();
        let mut sidebar_state = SidebarState::default();
        let mut library_corrupt_backup_pending = false;
        let library = match library_path.as_deref() {
            Some(path) => match HostLibrary::load_from_file(path) {
                Ok(lib) => lib,
                Err(err) => {
                    warn!(%err, path = %path.display(), "Failed to load hosts.toml; starting with empty library");
                    library_corrupt_backup_pending = path.exists();
                    sidebar_state.library_error_banner = Some(format!(
                        "Could not parse hosts.toml (original will be backed up before saving): {err}"
                    ));
                    HostLibrary::default()
                }
            },
            None => HostLibrary::default(),
        };

        let trust_store_path = known_certs_path();
        let trust_store = trust_store_path
            .as_deref()
            .map_or_else(TrustStore::default, |path| {
                TrustStore::load_from_file(path).unwrap_or_else(|err| {
                    warn!(%err, path = %path.display(), "Failed to load known_certs.toml; starting with empty pin store");
                    TrustStore::default()
                })
            });

        let wake_coalescer = Arc::new(WakeCoalescer::default());
        let wake_coalescer_cb = Arc::clone(&wake_coalescer);
        let wake_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if wake_coalescer_cb.request_wake() {
                let _ = proxy.send_event(UiWake);
            }
        });
        let rdp_watcher = RdpFolderWatcher::spawn(
            runtime.handle(),
            library.rdp_watch_dirs.clone(),
            Arc::clone(&wake_cb),
        );
        let update_dialog = UpdateDialogState::new(
            env!("CARGO_PKG_VERSION"),
            initial_placement.update_include_prereleases,
            initial_placement.auto_check_updates,
            initial_placement.custom_update_dir.clone(),
            Arc::clone(&wake_cb),
        );
        let keyboard_hook = KeyboardGrabHook::new(Arc::clone(&wake_cb));
        let single_instance = (!options.skip_single_instance)
            .then(|| SingleInstanceServer::start(Arc::clone(&wake_cb)));
        let mut workspace = TabWorkspace::new();
        workspace.audio_policy = initial_placement.default_audio_policy;
        workspace.clipboard_policy = initial_placement.default_clipboard_policy;

        Self {
            runtime,
            wake_coalescer,
            wake_cb,
            options,
            window: None,
            gpu: None,
            fatal_startup_error: None,
            egui_ctx,
            brand_icon,
            egui_winit: None,
            system_theme,
            workspace,
            library,
            library_path,
            library_corrupt_backup_pending,
            rdp_watcher,
            rdp_snapshot: RdpWatchSnapshot::default(),
            cred_store: native_credential_store(),
            trust_store: Arc::new(Mutex::new(trust_store)),
            trust_store_path,
            sidebar_open: initial_sidebar_open,
            sidebar_state,
            modifiers: ModifiersState::empty(),
            physical_mods: LocalModifierTracker::default(),
            event_tx,
            event_rx,
            tab_runtimes: HashMap::new(),
            auth_dialog: None,
            tls_dialog: None,
            tls_queue: VecDeque::new(),
            host_dialog: None,
            cred_dialog: None,
            quick_switcher: None,
            update_dialog,
            settings_dialog: SettingsDialogState::default(),
            certs_dialog: CertsDialogState::default(),
            diagnostics_dialog: DiagnosticsDialogState::default(),
            confirm_close_open: false,
            auto_grabbed_for_fullscreen: false,
            startup_restore_done: false,
            folders_popover: FoldersPopoverState::default(),
            hyperv_state: HyperVDiscoveryState::default(),
            tab_wall_state: TabWallState::default(),
            fullscreen_bar: FullscreenMiniBarState::default(),
            active_draw_rect: None,
            active_avail_rect: None,
            pointer_state: PointerFocusState::default(),
            window_focused: true,
            hook_win_down: 0,
            keyboard_hook,
            single_instance,
            unflushed_frame_uploads: 0,
            demo_counter: 1,
            window_state_path: window_state_file,
            saved_window_placement,
            window_placement: initial_placement,
        }
    }

    fn record_window_placement(&mut self) {
        let Some(win) = &self.window else {
            return;
        };
        let native_info = self.owner_hwnd().and_then(native_window_placement);
        let is_minimized =
            native_info.map_or_else(|| win.is_minimized().unwrap_or(false), |(_, _, _, min)| min);
        if is_minimized {
            return;
        }
        let maximized = native_info.map_or_else(|| win.is_maximized(), |(_, _, max, _)| max);
        self.window_placement.maximized = maximized;
        self.window_placement.sidebar_open = self.sidebar_open;
        self.window_placement.dark_mode = self.system_theme == SystemTheme::Dark;
        self.window_placement.update_include_prereleases =
            Some(self.update_dialog.include_prereleases);
        self.window_placement.auto_check_updates = self.update_dialog.auto_check_updates;
        self.window_placement.custom_update_dir = self.update_dialog.persisted_custom_update_dir();
        self.window_placement.default_audio_policy = self.workspace.audio_policy;
        self.window_placement.default_clipboard_policy = self.workspace.clipboard_policy;
        if !maximized && !self.workspace.fullscreen {
            let sz = win.inner_size();
            if sz.width >= 320 && sz.height >= 240 {
                self.window_placement.width = sz.width;
                self.window_placement.height = sz.height;
            }
            if let Ok(pos) = win.outer_position()
                && pos.x > -30_000
                && pos.y > -30_000
            {
                self.window_placement.x = Some(pos.x);
                self.window_placement.y = Some(pos.y);
            }
        } else if let Some((nx, ny, _, _)) = native_info
            && self.window_placement.x.is_none()
            && nx > -30_000
            && ny > -30_000
        {
            self.window_placement.x = Some(nx);
            self.window_placement.y = Some(ny);
        }
        self.snapshot_open_sessions_for_save();
    }

    fn persist_window_placement(&mut self) {
        self.record_window_placement();
        let Some(path) = self.window_state_path.as_deref() else {
            return;
        };
        if let Err(err) = self.window_placement.save_to_file_atomic(path) {
            warn!(%err, path = %path.display(), "Failed to persist window_state.toml");
        }
    }

    fn snapshot_open_sessions_for_save(&mut self) {
        // Never overwrite the user's real saved session list before startup restore finishes
        // or when running synthetic offline demos.
        if !self.startup_restore_done || self.options.demo_tabs > 0 {
            return;
        }
        let active_id = self.workspace.active_tab_id();
        let mut saved_tabs = Vec::new();
        let mut active_idx = None;
        for tab in self.workspace.tabs() {
            let is_demo = self
                .tab_runtimes
                .get(&tab.id)
                .and_then(|rt| rt.handle.as_ref())
                .is_some_and(|h| !h.is_live());
            if is_demo {
                continue;
            }
            if saved_tabs.len() >= MAX_SAVED_SESSION_TABS {
                break;
            }
            if active_id == Some(tab.id) {
                active_idx = Some(saved_tabs.len());
            }
            let in_library =
                !tab.host.id.is_empty() && self.library.host_by_id(&tab.host.id).is_some();
            saved_tabs.push(SavedSessionTab {
                host_id: in_library.then(|| tab.host.id.clone()),
                host: (!in_library).then(|| tab.host.clone()),
                scale_mode: tab.scale_mode,
                muted: tab.muted,
                audio_keep_playing: tab.audio_keep_playing,
                clipboard_enabled: tab.clipboard_enabled,
                clipboard_direction: tab.clipboard_direction,
            });
        }
        self.window_placement.last_open_tabs = saved_tabs;
        self.window_placement.last_active_tab_index = active_idx;
    }

    fn restore_previous_sessions(&mut self) {
        if self.options.demo_tabs > 0
            || !self.window_placement.restore_sessions_on_startup
            || self.window_placement.last_open_tabs.is_empty()
        {
            return;
        }
        let saved_tabs = self.window_placement.last_open_tabs.clone();
        let saved_active_idx = self.window_placement.last_active_tab_index;
        let auto_connect = self.window_placement.restore_auto_connect;

        let mut restored_ids = Vec::new();
        for saved in saved_tabs {
            let Some(host) = saved.resolve_host(&self.library) else {
                continue;
            };
            let tab_id = self.workspace.open_tab(host.clone());
            if let Some(tab) = self.workspace.tab_mut(tab_id) {
                tab.scale_mode = saved.scale_mode;
                tab.muted = saved.muted;
                tab.audio_keep_playing = saved.audio_keep_playing;
                tab.clipboard_enabled = saved.clipboard_enabled;
                tab.clipboard_direction = saved.clipboard_direction;
                tab.status = TabStatus::Disconnected {
                    reason: if auto_connect {
                        "Restored session — click Reconnect to sign in".to_owned()
                    } else {
                        "Restored session — click Reconnect to connect".to_owned()
                    },
                };
            }
            self.tab_runtimes.insert(tab_id, TabRuntime::default());
            restored_ids.push(tab_id);

            if auto_connect {
                // Only auto-connect silently when credentials are already stored (or Hyper-V SSO),
                // so startup never spams overlapping password prompts.
                if cfg!(windows)
                    && matches!(host.transport, TransportKind::HyperVVmConnect { .. })
                    && host.auth == AuthMode::SspiSso
                {
                    self.start_live_session(tab_id, &host, None, false);
                } else {
                    let mut ignored_banner = None;
                    let (_has_saved, auto_creds) = self.resolve_saved_credentials_for_connect(
                        tab_id,
                        &host,
                        false,
                        &mut ignored_banner,
                    );
                    if let Some(creds) = auto_creds {
                        self.start_live_session(tab_id, &host, Some(creds), true);
                    }
                }
            }
        }

        if let Some(idx) = saved_active_idx
            && let Some(&id) = restored_ids.get(idx)
        {
            self.switch_active_tab(id);
        } else if let Some(&first_id) = restored_ids.first() {
            self.switch_active_tab(first_id);
        }
        self.sync_channel_arbitration();
    }

    fn has_modal_open(&self) -> bool {
        self.auth_dialog.is_some()
            || self.tls_dialog.is_some()
            || self.host_dialog.is_some()
            || self.cred_dialog.is_some()
            || self.quick_switcher.is_some()
            || self.update_dialog.open
            || self.settings_dialog.open
            || self.certs_dialog.open
            || self.diagnostics_dialog.open
            || self.confirm_close_open
            || self.folders_popover.open_for_tab.is_some()
    }

    fn persist_trust_store(&self) {
        let Some(path) = self.trust_store_path.as_deref() else {
            return;
        };
        if let Ok(store) = self.trust_store.lock()
            && let Err(err) = store.save_to_file_atomic(path)
        {
            warn!(%err, path = %path.display(), "Failed to persist known_certs.toml");
        }
    }

    fn sync_keyboard_grab_hook(&mut self) {
        let should_grab = self.workspace.keyboard_grabbed
            && self.window_focused
            && self.active_live_tab_id().is_some()
            && !self.has_modal_open()
            && !self.workspace.tab_wall_open;
        let hwnd = should_grab.then(|| self.owner_hwnd()).flatten();
        if hwnd.is_none() {
            self.hook_win_down = 0;
        }
        self.keyboard_hook.set_active(hwnd);
    }

    fn drain_keyboard_hook(&mut self) -> usize {
        let mut count = 0usize;
        while let Some(ev) = self.keyboard_hook.try_recv() {
            count += 1;
            if ev.is_win_key {
                let bit = if ev.scancode == 0x5B { 1u8 } else { 2u8 };
                if ev.pressed {
                    self.hook_win_down |= bit;
                } else {
                    self.hook_win_down &= !bit;
                }
            }
            if let Some(active_id) = self.active_live_tab_id()
                && let Some(rt) = self.tab_runtimes.get_mut(&active_id)
                && let Some(handle) = &rt.handle
            {
                let sc = Scancode::from_u8(ev.extended, ev.scancode);
                let op = if ev.pressed {
                    InputOp::KeyPressed(sc)
                } else {
                    InputOp::KeyReleased(sc)
                };
                handle.send_input_ops(&mut rt.input_state, [op]);
            }
        }
        count
    }

    fn drain_single_instance_ipc(&mut self) -> usize {
        let mut incoming = Vec::new();
        if let Some(server) = &self.single_instance {
            while let Some(msg) = server.try_recv() {
                incoming.push(msg);
            }
        }
        if incoming.is_empty() {
            return 0;
        }
        if let Some(hwnd) = self.owner_hwnd() {
            bring_window_to_foreground(hwnd);
        }
        let count = incoming.len();
        for msg in incoming {
            for path in msg.open_rdp_files {
                self.open_rdp_file_path(&path);
            }
            for host in msg.connect_hosts {
                self.open_or_focus_host(host);
            }
        }
        count
    }

    fn open_rdp_file_path(&mut self, path: &std::path::Path) {
        match std::fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| {
                parse_rdp_bytes(&bytes, Some(path.to_path_buf())).map_err(|e| e.to_string())
            }) {
            Ok(rdp) => {
                self.open_or_focus_host(rdp.host);
            }
            Err(err) => {
                self.sidebar_state.library_error_banner =
                    Some(format!("Failed to open {}: {err}", path.display()));
            }
        }
    }

    fn open_or_focus_host(&mut self, host: HostEntry) {
        if let Some(existing_id) = self.workspace.find_tab_for_host(&host) {
            self.switch_active_tab(existing_id);
        } else {
            self.open_live_tab(host);
        }
    }

    fn build_diagnostics_snapshot(&mut self) -> DiagnosticsSnapshot {
        let platform = self.diagnostics_dialog.platform();
        let (gpu_backend, gpu_adapter) = self.gpu.as_ref().map_or_else(
            || ("Initializing".to_owned(), "Unknown".to_owned()),
            |g| (g.backend_label.clone(), g.adapter_name.clone()),
        );
        let gpu_res = self.gpu.as_ref().and_then(|g| {
            g.egui_renderer
                .callback_resources
                .get::<DesktopGpuResources>()
        });
        let tabs: Vec<TabDiagnosticRow> = self
            .workspace
            .tabs()
            .iter()
            .map(|tab| {
                let rt = self.tab_runtimes.get(&tab.id);
                let dirty_uploads = gpu_res
                    .and_then(|res| res.stats(tab.id.0))
                    .map_or(0, |s| s.dirty_uploads);
                let (status, resolution) = match &tab.status {
                    TabStatus::Live {
                        width,
                        height,
                        rtt_ms,
                    } => {
                        let st = match rtt_ms {
                            Some(ms) => format!("Live ({ms} ms)"),
                            None => "Live".to_owned(),
                        };
                        (st, format!("{width}×{height}"))
                    }
                    TabStatus::Connecting => ("Connecting".to_owned(), "-".to_owned()),
                    TabStatus::AwaitingCredentials => ("Sign-in".to_owned(), "-".to_owned()),
                    TabStatus::AwaitingTlsTrust => ("TLS Trust".to_owned(), "-".to_owned()),
                    TabStatus::Reconnecting { attempt } => {
                        (format!("Reconnect #{attempt}"), "-".to_owned())
                    }
                    TabStatus::Disconnected { .. } => ("Disconnected".to_owned(), "-".to_owned()),
                    TabStatus::Failed { .. } => ("Failed".to_owned(), "-".to_owned()),
                };
                let mut flags = Vec::new();
                if rt.is_some_and(|r| r.auth.kerberos) {
                    flags.push("Kerberos");
                } else if rt.is_some_and(|r| r.auth.tls) {
                    flags.push("TLS");
                }
                if tab.via_gateway {
                    flags.push("Gateway");
                }
                if matches!(tab.host.transport, TransportKind::HyperVVmConnect { .. }) {
                    flags.push("VMConnect");
                }
                if rt.is_none_or(|r| r.handle.as_ref().is_none_or(|h| !h.is_live())) {
                    flags.push("Demo");
                }
                TabDiagnosticRow {
                    name: tab.host.name.clone(),
                    endpoint: tab.host.endpoint(),
                    status,
                    resolution,
                    dirty_uploads,
                    transport: if flags.is_empty() {
                        "RDP".to_owned()
                    } else {
                        flags.join(" · ")
                    },
                }
            })
            .collect();
        let pinned_cert_count = self.trust_store.lock().map_or(0, |store| store.pins.len());
        DiagnosticsSnapshot {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            gpu_backend,
            gpu_adapter,
            platform,
            ipc_active: self
                .single_instance
                .as_ref()
                .is_some_and(SingleInstanceServer::is_active),
            kbd_hook_supported: KeyboardGrabHook::is_supported(),
            kbd_hook_active: self.keyboard_hook.is_active(),
            hosts_path: self.library_path.as_ref().map(|p| p.display().to_string()),
            certs_path: self
                .trust_store_path
                .as_ref()
                .map(|p| p.display().to_string()),
            state_path: self
                .window_state_path
                .as_ref()
                .map(|p| p.display().to_string()),
            pinned_cert_count,
            saved_host_count: self.library.hosts.len(),
            saved_cred_count: self.library.credentials.len(),
            tabs,
        }
    }

    fn owner_hwnd(&self) -> Option<isize> {
        let win = self.window.as_ref()?;
        let handle = win.window_handle().ok()?;
        match handle.as_raw() {
            RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
            _ => None,
        }
    }

    fn persist_library(&mut self) {
        let Some(path) = self.library_path.as_deref() else {
            self.sidebar_state.library_error_banner =
                Some("Unable to resolve per-user hosts.toml config directory.".to_owned());
            return;
        };
        if self.library_corrupt_backup_pending && path.exists() {
            let backup_path = path.with_file_name("hosts.toml.corrupt.bak");
            if let Err(err) = std::fs::copy(path, &backup_path) {
                warn!(%err, backup = %backup_path.display(), "Failed to back up corrupt hosts.toml before overwrite");
            } else {
                self.library_corrupt_backup_pending = false;
            }
        }
        match self.library.save_to_file_atomic(path) {
            Ok(()) => {
                self.sidebar_state.library_error_banner = None;
            }
            Err(err) => {
                warn!(%err, path = %path.display(), "Failed to persist hosts.toml");
                self.sidebar_state.library_error_banner =
                    Some(format!("Failed to save hosts.toml: {err}"));
            }
        }
    }

    fn set_fullscreen(&mut self, enable: bool) {
        let target = enable && !self.workspace.tabs().is_empty();
        if self.workspace.fullscreen == target {
            return;
        }
        self.release_active_tab_inputs();
        self.workspace.fullscreen = target;
        if let Some(win) = &self.window {
            win.set_fullscreen(target.then_some(Fullscreen::Borderless(None)));
        }
        if target {
            self.fullscreen_bar.on_enter_fullscreen(Instant::now());
            if self.window_placement.auto_grab_in_fullscreen && !self.workspace.keyboard_grabbed {
                self.workspace.keyboard_grabbed = true;
                self.auto_grabbed_for_fullscreen = true;
            }
        } else {
            self.fullscreen_bar.on_exit_fullscreen();
            if self.auto_grabbed_for_fullscreen {
                self.workspace.keyboard_grabbed = false;
                self.auto_grabbed_for_fullscreen = false;
            }
        }
        self.sync_keyboard_grab_hook();
        if let Some(active_id) = self.workspace.active_tab_id()
            && let Some(rt) = self.tab_runtimes.get_mut(&active_id)
        {
            rt.last_requested_resize = None;
        }
    }

    fn set_tab_wall(&mut self, open: bool) {
        let target = open && !self.workspace.tabs().is_empty();
        if target {
            self.release_active_tab_inputs();
            self.restore_local_cursor();
            self.pointer_state.desktop_focused = false;
            let active_idx = self
                .workspace
                .active_tab_id()
                .and_then(|id| self.workspace.tab_index(id));
            self.tab_wall_state
                .sync_to_active(active_idx, self.workspace.tabs().len());
        }
        self.workspace.tab_wall_open = target;
        self.sync_channel_arbitration();
    }

    /// Synchronizes both active-tab audio and clipboard arbitration across all open tabs.
    fn sync_channel_arbitration(&mut self) {
        self.sync_audio_arbitration();
        self.sync_clipboard_arbitration();
    }

    /// Pushes current `TabWorkspace` audio arbitration state lock-free to every open tab.
    fn sync_audio_arbitration(&self) {
        for tab in self.workspace.tabs() {
            if let Some(rt) = self.tab_runtimes.get(&tab.id)
                && let Some(handle) = &rt.handle
            {
                handle.set_audio_enabled(self.workspace.tab_allows_audio(tab.id));
            }
        }
    }

    /// Applies 3-phase multi-tab clipboard arbitration (disable inactive -> enable active ->
    /// anti-leak local clipboard push when no tab owns the OS clipboard).
    fn sync_clipboard_arbitration(&mut self) {
        let tab_policies: Vec<(TabId, TabClipboardPolicy)> = self
            .workspace
            .tabs()
            .iter()
            .map(|tab| (tab.id, self.workspace.tab_clipboard_policy(tab.id)))
            .collect();

        for &(id, policy) in &tab_policies {
            if let Some(rt) = self.tab_runtimes.get(&id)
                && let Some(handle) = &rt.handle
            {
                handle.set_clipboard_active(policy != TabClipboardPolicy::Disabled);
            }
        }

        let policy_map: HashMap<TabId, ClipboardSyncPolicy> = tab_policies
            .into_iter()
            .map(|(id, policy)| (id, to_native_sync_policy(policy)))
            .collect();

        let mut entries: Vec<(ClipboardSyncPolicy, &mut TabClipboard)> = self
            .tab_runtimes
            .iter_mut()
            .filter_map(|(id, rt)| {
                let cb = rt.clipboard.as_mut()?;
                let desired = policy_map
                    .get(id)
                    .copied()
                    .unwrap_or(ClipboardSyncPolicy::Disabled);
                Some((desired, cb))
            })
            .collect();

        if !entries.is_empty() {
            let _ = arbitrate_tab_clipboards(&mut entries);
        }
    }

    fn any_other_tab_owns_os_clipboard(&self, exclude: TabId) -> bool {
        self.tab_runtimes.iter().any(|(&id, rt)| {
            id != exclude
                && rt
                    .clipboard
                    .as_ref()
                    .is_some_and(ClipboardBridge::owns_os_clipboard)
        })
    }

    fn poll_tab_clipboards(&mut self) {
        for rt in self.tab_runtimes.values_mut() {
            if let Some(cb) = rt.clipboard.as_mut() {
                cb.poll();
            }
        }
    }

    fn toggle_tab_mute(&mut self, tab_id: TabId) {
        if let Some(tab) = self.workspace.tab_mut(tab_id)
            && tab.host.audio
        {
            tab.muted = !tab.muted;
            self.sync_audio_arbitration();
        }
    }

    fn toggle_tab_keep_audio(&mut self, tab_id: TabId) {
        if let Some(tab) = self.workspace.tab_mut(tab_id)
            && tab.host.audio
        {
            tab.audio_keep_playing = !tab.audio_keep_playing;
            self.sync_audio_arbitration();
        }
    }

    fn cycle_audio_policy(&mut self) {
        self.workspace.audio_policy = self.workspace.audio_policy.cycle();
        self.sync_audio_arbitration();
    }

    fn toggle_tab_clipboard(&mut self, tab_id: TabId) {
        if let Some(tab) = self.workspace.tab_mut(tab_id)
            && tab.host.clipboard
        {
            tab.clipboard_enabled = !tab.clipboard_enabled;
            self.sync_clipboard_arbitration();
        }
    }

    fn cycle_tab_clipboard_direction(&mut self, tab_id: TabId) {
        if let Some(tab) = self.workspace.tab_mut(tab_id)
            && tab.host.clipboard
        {
            tab.clipboard_direction = tab.clipboard_direction.cycle();
            self.sync_clipboard_arbitration();
        }
    }

    fn cycle_clipboard_policy(&mut self) {
        self.workspace.clipboard_policy = self.workspace.clipboard_policy.cycle();
        self.sync_clipboard_arbitration();
    }

    fn cycle_active_tab(&mut self, delta: isize) {
        self.release_active_tab_inputs();
        self.workspace.cycle_tab(delta);
        self.pointer_state.cursor_applied_remote = false;
        if let Some(id) = self.workspace.active_tab_id()
            && let Some(rt) = self.tab_runtimes.get_mut(&id)
        {
            rt.cursor_dirty = true;
        }
        self.sync_channel_arbitration();
    }

    fn open_quick_switcher(&mut self) {
        self.release_active_tab_inputs();
        self.restore_local_cursor();
        self.pointer_state.desktop_focused = false;
        self.quick_switcher = Some(QuickSwitcherState::open());
    }

    fn build_switcher_candidates(&self) -> Vec<SwitcherCandidate> {
        let mut candidates = Vec::new();
        self.push_open_tab_candidates(&mut candidates);
        self.push_saved_host_candidates(&mut candidates);
        self.push_imported_rdp_candidates(&mut candidates);
        candidates
    }

    fn push_open_tab_candidates(&self, candidates: &mut Vec<SwitcherCandidate>) {
        let active_id = self.workspace.active_tab_id();
        for tab in self.workspace.tabs() {
            let (status_label, is_live) = match &tab.status {
                TabStatus::Live { width, height, .. } => (format!("Live {width}×{height}"), true),
                TabStatus::Connecting => ("Connecting".to_owned(), false),
                TabStatus::AwaitingCredentials => ("Sign-in".to_owned(), false),
                TabStatus::AwaitingTlsTrust => ("Verify TLS".to_owned(), false),
                TabStatus::Reconnecting { attempt } => (format!("Reconnecting #{attempt}"), false),
                TabStatus::Disconnected { .. } => ("Disconnected".to_owned(), false),
                TabStatus::Failed { .. } => ("Failed".to_owned(), false),
            };
            let mut subtitle_parts = vec![tab.host.endpoint()];
            if !tab.host.folder.is_empty() {
                subtitle_parts.push(tab.host.folder.clone());
            }
            candidates.push(SwitcherCandidate {
                kind: SwitcherItemKind::OpenTab {
                    tab_id: tab.id,
                    status_label,
                    is_live,
                    is_active: active_id == Some(tab.id),
                },
                title: tab.host.name.clone(),
                subtitle: subtitle_parts.join(" · "),
                search_fields: host_search_fields(&tab.host),
                host: Some(tab.host.clone()),
            });
        }
    }

    fn push_saved_host_candidates(&self, candidates: &mut Vec<SwitcherCandidate>) {
        for host in &self.library.hosts {
            let mut subtitle_parts = vec![host.endpoint()];
            if !host.folder.is_empty() {
                subtitle_parts.push(host.folder.clone());
            }
            if !host.tags.is_empty() {
                subtitle_parts.push(
                    host.tags
                        .iter()
                        .map(|t| format!("#{t}"))
                        .collect::<Vec<_>>()
                        .join(" "),
                );
            }
            candidates.push(SwitcherCandidate {
                kind: SwitcherItemKind::SavedHost {
                    host_id: host.id.clone(),
                },
                title: host.name.clone(),
                subtitle: subtitle_parts.join(" · "),
                search_fields: host_search_fields(host),
                host: Some(host.clone()),
            });
        }
    }

    fn push_imported_rdp_candidates(&self, candidates: &mut Vec<SwitcherCandidate>) {
        for (root, rdp) in self.rdp_snapshot.all_imported() {
            let root_name = root.file_name().and_then(|n| n.to_str()).unwrap_or("rdp");
            let mut subtitle_parts = vec![rdp.host.endpoint(), root_name.to_owned()];
            if !rdp.host.folder.is_empty() {
                subtitle_parts.push(rdp.host.folder.clone());
            }
            let mut search_fields = host_search_fields(&rdp.host);
            search_fields.push(root_name.to_owned());
            search_fields.push("rdp".to_owned());
            if let Some(path) = &rdp.source_path {
                search_fields.push(path.to_string_lossy().into_owned());
            }
            candidates.push(SwitcherCandidate {
                kind: SwitcherItemKind::ImportedRdp {
                    source_path: rdp.source_path.clone().unwrap_or_default(),
                    is_signed: rdp.is_signed,
                },
                title: rdp.host.name.clone(),
                subtitle: subtitle_parts.join(" · "),
                search_fields,
                host: Some(rdp.host.clone()),
            });
        }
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
            let w = (f64::from(avail.width()) * ppp)
                .round()
                .clamp(640.0, 8192.0) as u16;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let h = (f64::from(avail.height()) * ppp)
                .round()
                .clamp(480.0, 8192.0) as u16;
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
            let w =
                u16::try_from(sz.width.saturating_sub(sidebar_px).clamp(640, 8192)).unwrap_or(1280);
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
            self.sync_channel_arbitration();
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
        self.sync_channel_arbitration();
    }

    fn open_live_tab(&mut self, mut host: HostEntry) {
        if host.id.trim().is_empty() && host.scale_mode == ScaleMode::FitResize {
            host.scale_mode = self.window_placement.default_scale_mode;
        }
        self.release_active_tab_inputs();
        let tab_id = self.workspace.open_tab(host.clone());
        self.tab_runtimes.insert(tab_id, TabRuntime::default());
        self.sync_channel_arbitration();
        self.persist_window_placement();
        self.initiate_live_connect(tab_id, host, false, None);
    }

    fn resolve_saved_credentials_for_connect(
        &mut self,
        tab_id: TabId,
        host: &HostEntry,
        force_prompt: bool,
        error_banner: &mut Option<String>,
    ) -> (bool, Option<SessionCredentials>) {
        // Check a linked reusable credential from the sidebar Credentials library first.
        if host.auth != AuthMode::Prompt
            && let Some(cred_id) = host.credential_id.as_deref()
            && let Some(cred_entry) = self.library.credential_by_id(cred_id).cloned()
        {
            let store_key = named_credential_key(cred_id);
            match self.cred_store.get(&store_key) {
                Ok(secret) if !secret.password.is_empty() => {
                    if let Some(rt) = self.tab_runtimes.get_mut(&tab_id) {
                        rt.auth.saved_cred = SavedCredStatus::Available;
                    }
                    let auto_creds = (!force_prompt).then(|| SessionCredentials {
                        username: cred_entry.username,
                        domain: cred_entry.domain,
                        password: secret.password.clone(),
                        gateway_username: None,
                        gateway_password: None,
                    });
                    return (true, auto_creds);
                }
                Ok(_) | Err(CredentialError::NotFound | CredentialError::UnsupportedPlatform) => {
                    if error_banner.is_none() {
                        *error_banner = Some(format!(
                            "Password for saved credential '{}' is not stored in {} on this machine yet.",
                            cred_entry.name,
                            self.cred_store.backend_name()
                        ));
                    }
                }
                Err(err) => {
                    warn!(%err, cred_id, "Named credential lookup failed");
                }
            }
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
        let auto_creds = if !force_prompt
            && let Some(saved) = stored_cred
            && host
                .username
                .as_deref()
                .is_none_or(|u| u.eq_ignore_ascii_case(&saved.username))
            && !saved.username.is_empty()
            && !saved.password.is_empty()
        {
            Some(SessionCredentials {
                username: saved.username.clone(),
                domain: host.domain.clone(),
                password: saved.password.clone(),
                gateway_username: None,
                gateway_password: None,
            })
        } else {
            None
        };
        (has_saved, auto_creds)
    }

    fn initiate_live_connect(
        &mut self,
        tab_id: TabId,
        host: HostEntry,
        force_prompt: bool,
        mut error_banner: Option<String>,
    ) {
        // Cancel any previous session and tear down its main-thread clipboard bridge before reconnecting.
        if let Some(rt) = self.tab_runtimes.get_mut(&tab_id) {
            if let Some(old) = rt.handle.take() {
                old.disconnect_immediate();
            }
            if let Some(old_cb) = rt.clipboard.take() {
                old_cb.detach();
                drop(old_cb);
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

        let (has_saved, auto_creds) = self.resolve_saved_credentials_for_connect(
            tab_id,
            &host,
            force_prompt,
            &mut error_banner,
        );
        if let Some(creds) = auto_creds {
            self.start_live_session(tab_id, &host, Some(creds), true);
            return;
        }

        // Prompt interactively in zeroized memory.
        if let Some(tab) = self.workspace.tab_mut(tab_id) {
            tab.status = TabStatus::AwaitingCredentials;
        }
        self.pointer_state.desktop_focused = false;
        let can_link_to_host = self.library.host_by_id(&host.id).is_some();
        self.auth_dialog = Some(AuthDialogState::new(
            tab_id,
            host,
            default_username_hint(),
            Self::os_store_supported(),
            self.cred_store.backend_name().to_owned(),
            has_saved,
            self.library.credentials.clone(),
            can_link_to_host,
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
        // Ensure any previously active tab is downgraded before spawning this tab's bridge.
        self.sync_channel_arbitration();

        let (mut clipboard_owner, clipboard_attachment) = if host.clipboard {
            let mut initial_policy = self.workspace.tab_clipboard_policy(tab_id);
            // If another tab currently owns the local OS clipboard, withhold `local_to_remote`
            // during initial `CLIPRDR` handshake so `RemoteRequestsFormatList` cannot leak
            // the other remote session's data into this new session.
            if self.any_other_tab_owns_os_clipboard(tab_id) {
                initial_policy = match initial_policy {
                    TabClipboardPolicy::Bidirectional | TabClipboardPolicy::RemoteToLocal => {
                        TabClipboardPolicy::RemoteToLocal
                    }
                    TabClipboardPolicy::LocalToRemote | TabClipboardPolicy::Disabled => {
                        TabClipboardPolicy::Disabled
                    }
                };
            }
            match TabClipboard::new(initial_policy) {
                Ok((owner, attachment)) => (Some(owner), Some(attachment)),
                Err(err) => {
                    warn!(%err, tab_id = tab_id.0, "OS clipboard unavailable; continuing session without clipboard redirection");
                    (None, None)
                }
            }
        } else {
            (None, None)
        };

        let (init_w, init_h, scale_pct) = self.current_initial_desktop_extent();
        let connect = SessionConnectConfig {
            host: host.clone(),
            credentials,
            initial_width: init_w,
            initial_height: init_h,
            scale_factor: scale_pct,
            keyboard_layout: keyboard_layout(),
            client_name: local_computer_name(),
            auto_reconnect_attempts: self.window_placement.auto_reconnect_attempts.min(10),
            trust_store: Arc::clone(&self.trust_store),
            trust_store_path: self.trust_store_path.clone(),
            wake_ui: Some(Arc::clone(&self.wake_cb)),
            clipboard: clipboard_attachment,
            initial_audio_muted: !self.workspace.tab_allows_audio(tab_id),
        };

        if let Some(tab) = self.workspace.tab_mut(tab_id) {
            tab.status = TabStatus::Connecting;
            tab.via_gateway = host.gateway.is_some();
        }

        match spawn_live_session(
            self.runtime.handle(),
            tab_id,
            connect,
            self.event_tx.clone(),
        ) {
            Ok(handle) => {
                let rt = self.tab_runtimes.entry(tab_id).or_default();
                if let Some(old_cb) = std::mem::replace(&mut rt.clipboard, clipboard_owner.take()) {
                    old_cb.detach();
                    drop(old_cb);
                }
                rt.handle = Some(handle);
                rt.remote_size = (init_w, init_h);
                if used_saved_credential {
                    rt.auth.saved_cred = SavedCredStatus::Used;
                }
                rt.status_note = Some("Handshaking…".to_owned());
                self.pointer_state.desktop_focused = true;
                self.sync_channel_arbitration();
            }
            Err(err) => {
                drop(clipboard_owner);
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
            if let Some(cb) = rt.clipboard.take() {
                cb.detach();
                drop(cb);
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

        let was_fullscreen = self.workspace.fullscreen;
        self.workspace.close_tab(id);
        if was_fullscreen && !self.workspace.fullscreen {
            if let Some(win) = &self.window {
                win.set_fullscreen(None);
            }
            self.fullscreen_bar.on_exit_fullscreen();
        }
        if self.workspace.tabs().is_empty() {
            self.workspace.tab_wall_open = false;
        }
        self.tab_wall_state.clamp(self.workspace.tabs().len());
        if let Some(gpu) = self.gpu.as_mut()
            && let Some(res) = gpu
                .egui_renderer
                .callback_resources
                .get_mut::<DesktopGpuResources>()
        {
            res.remove_tab(id.0);
        }
        self.restore_local_cursor();
        self.sync_channel_arbitration();
        self.persist_window_placement();
    }

    fn shutdown_all_sessions(&mut self) {
        self.keyboard_hook.set_active(None);
        self.single_instance = None;
        self.rdp_watcher.shutdown();
        self.tls_dialog = None;
        self.tls_queue.clear();
        self.auth_dialog = None;
        self.host_dialog = None;
        self.cred_dialog = None;
        self.quick_switcher = None;
        self.settings_dialog.open = false;
        self.certs_dialog.open = false;
        self.diagnostics_dialog.open = false;
        self.confirm_close_open = false;
        self.folders_popover.close();
        for (_, mut rt) in self.tab_runtimes.drain() {
            rt.pending_reconnect = None;
            if let Some(handle) = rt.handle.take() {
                handle.disconnect_immediate();
            }
            if let Some(cb) = rt.clipboard.take() {
                cb.detach();
                drop(cb);
            }
        }
    }

    fn promote_next_tls_dialog(&mut self) {
        if self.tls_dialog.is_none() {
            self.tls_dialog = self.tls_queue.pop_front();
        }
    }

    fn drain_session_events(&mut self) -> DrainOutcome {
        self.wake_coalescer.begin_drain();
        let mut processed = 0usize;
        processed += self.drain_keyboard_hook();
        processed += self.drain_single_instance_ipc();
        if let Some(snapshot) = self.rdp_watcher.poll_latest() {
            self.rdp_snapshot = snapshot;
            processed += 1;
        }
        if self.hyperv_state.poll() {
            processed += 1;
        }
        while processed < MAX_EVENTS_PER_DRAIN {
            let Ok(ev) = self.event_rx.try_recv() else {
                break;
            };
            processed += 1;
            self.handle_session_event(ev);
        }
        let hit_limit = processed == MAX_EVENTS_PER_DRAIN;
        if hit_limit {
            (self.wake_cb)();
        }
        DrainOutcome {
            processed,
            hit_limit,
        }
    }

    fn flush_pending_gpu_uploads(&mut self) {
        if self.unflushed_frame_uploads == 0 {
            return;
        }
        if let Some(gpu) = self.gpu.as_ref() {
            gpu.queue.submit(std::iter::empty());
            self.unflushed_frame_uploads = 0;
        }
    }

    #[allow(clippy::too_many_lines)]
    fn handle_session_event(&mut self, ev: SessionEvent) {
        // Drop late in-flight events from closed tabs immediately so we never re-allocate
        // a leaked GPU texture or present a stale TLS/reconnect prompt.
        if !self.tab_runtimes.contains_key(&ev.tab_id()) {
            return;
        }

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
                    && res.upload_dirty_rect(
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
                    )
                {
                    self.unflushed_frame_uploads = self.unflushed_frame_uploads.saturating_add(1);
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
                    && self.pointer_state.desktop_focused
                    && self.pointer_state.cursor_over_desktop
                    && !self.workspace.tab_wall_open
                    && !self.has_modal_open()
                    && let (Some(win), Some(draw_rect), Some(rt)) = (
                        &self.window,
                        self.active_draw_rect,
                        self.tab_runtimes.get(&tab_id),
                    )
                    && win.has_focus()
                    && !win.is_minimized().unwrap_or(false)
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
                        auto_proceed_at: Instant::now() + auto_reconnect_backoff(attempt),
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
                    if let Some(cb) = rt.clipboard.take() {
                        cb.detach();
                        drop(cb);
                    }
                }
                if let Some(tab) = self.workspace.tab_mut(tab_id) {
                    tab.status = TabStatus::Disconnected { reason };
                }
                self.sync_clipboard_arbitration();
            }
            SessionEvent::Failed {
                tab_id,
                error,
                auth_error,
            } => {
                let used_saved = self.tab_runtimes.get_mut(&tab_id).is_some_and(|rt| {
                    rt.handle = None;
                    rt.pending_reconnect = None;
                    if let Some(cb) = rt.clipboard.take() {
                        cb.detach();
                        drop(cb);
                    }
                    rt.auth.saved_cred == SavedCredStatus::Used
                });
                let host_opt = self.workspace.tab(tab_id).map(|t| t.host.clone());
                if let Some(tab) = self.workspace.tab_mut(tab_id) {
                    tab.status = TabStatus::Failed {
                        error: error.clone(),
                    };
                }
                self.sync_clipboard_arbitration();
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
        // Always release any in-flight local modifiers (e.g. Ctrl+Alt) on the active remote
        // session before executing a local chord so modifier keys never stick remotely.
        self.release_active_tab_inputs();
        match action {
            ChordAction::ToggleKeyboardGrab => {
                self.workspace.keyboard_grabbed = !self.workspace.keyboard_grabbed;
                self.sync_keyboard_grab_hook();
            }
            ChordAction::PreviousTab => {
                self.cycle_active_tab(-1);
            }
            ChordAction::NextTab => {
                self.cycle_active_tab(1);
            }
            ChordAction::SelectTabIndex(idx) => {
                if let Some(tab) = self.workspace.tabs().get(idx) {
                    let id = tab.id;
                    self.switch_active_tab(id);
                }
            }
            ChordAction::ToggleTabWall => {
                self.set_tab_wall(!self.workspace.tab_wall_open);
            }
            ChordAction::ToggleFullscreen => {
                self.set_fullscreen(!self.workspace.fullscreen);
            }
            ChordAction::OpenQuickSwitcher => {
                self.open_quick_switcher();
            }
            ChordAction::OpenSettings => {
                self.open_settings_modal();
            }
        }
    }

    fn open_settings_modal(&mut self) {
        self.release_active_tab_inputs();
        self.restore_local_cursor();
        self.pointer_state.desktop_focused = false;
        self.settings_dialog.open(&self.window_placement);
    }

    fn apply_theme(&mut self, dark_mode: bool) {
        self.system_theme = if dark_mode {
            SystemTheme::Dark
        } else {
            SystemTheme::Light
        };
        apply_rdptab_theme(&self.egui_ctx, self.system_theme);
        if let Some(hwnd) = self.owner_hwnd() {
            apply_native_window_chrome(hwnd, self.system_theme);
        }
        self.persist_window_placement();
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
        let phys_w = (f64::from(avail.width()) * ppp)
            .round()
            .clamp(200.0, 8192.0) as u16
            & !1;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let phys_h = (f64::from(avail.height()) * ppp)
            .round()
            .clamp(200.0, 8192.0) as u16;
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

    fn link_host_to_credential(&mut self, tab_id: TabId, host: &mut HostEntry, cred_id: &str) {
        host.credential_id = Some(cred_id.to_owned());
        if let Some(saved) = self.library.host_by_id(&host.id).cloned() {
            let mut updated = saved;
            updated.credential_id = Some(cred_id.to_owned());
            self.library.upsert_host(updated);
            self.persist_library();
        }
        if let Some(tab) = self.workspace.tab_mut(tab_id) {
            tab.host.credential_id = Some(cred_id.to_owned());
        }
    }

    fn persist_submitted_credentials(
        &mut self,
        tab_id: TabId,
        host: &mut HostEntry,
        credentials: &SessionCredentials,
        save_as_reusable_name: Option<String>,
        link_to_host: bool,
    ) -> bool {
        let secret = SecretCredential {
            username: credentials.username.clone(),
            password: credentials.password.clone(),
        };
        if let Some(reusable_name) = save_as_reusable_name {
            let hint = if reusable_name.is_empty() {
                credentials.username.as_str()
            } else {
                reusable_name.as_str()
            };
            let new_id = self.library.next_unique_credential_id(hint);
            let key = named_credential_key(&new_id);
            match self.cred_store.set(&key, &secret) {
                Ok(()) => {
                    self.library.upsert_credential(CredentialEntry {
                        id: new_id.clone(),
                        name: reusable_name,
                        username: credentials.username.clone(),
                        domain: credentials.domain.clone(),
                    });
                    if link_to_host {
                        self.link_host_to_credential(tab_id, host, &new_id);
                    } else {
                        self.persist_library();
                    }
                    true
                }
                Err(err) => {
                    warn!(%err, cred_id = %new_id, "Failed to persist reusable credential to OS store");
                    false
                }
            }
        } else if let Some(linked_id) = host.credential_id.clone()
            && let Some(existing) = self.library.credential_by_id(&linked_id).cloned()
        {
            let key = named_credential_key(&linked_id);
            if let Err(err) = self.cred_store.set(&key, &secret) {
                warn!(%err, cred_id = %linked_id, "Failed to update linked credential in OS store");
                false
            } else {
                if existing.username != credentials.username
                    || existing.domain != credentials.domain
                {
                    self.library.upsert_credential(CredentialEntry {
                        id: existing.id,
                        name: existing.name,
                        username: credentials.username.clone(),
                        domain: credentials.domain.clone(),
                    });
                    self.persist_library();
                }
                true
            }
        } else if let Err(err) = self.cred_store.set(&host.endpoint(), &secret) {
            warn!(%err, endpoint = %host.endpoint(), "Failed to persist credentials to OS store");
            false
        } else {
            true
        }
    }

    fn apply_saved_credential_pick(
        &mut self,
        tab_id: TabId,
        mut host: HostEntry,
        credential_id: &str,
        link_to_host: bool,
    ) {
        if link_to_host {
            self.link_host_to_credential(tab_id, &mut host, credential_id);
        }
        let Some(entry) = self.library.credential_by_id(credential_id).cloned() else {
            if let Some(dlg) = self.auth_dialog.as_mut() {
                dlg.error_banner = Some("Selected saved credential no longer exists.".to_owned());
            }
            return;
        };
        let key = named_credential_key(credential_id);
        match self.cred_store.get(&key) {
            Ok(secret) if !secret.password.is_empty() => {
                self.auth_dialog = None;
                if let Some(rt) = self.tab_runtimes.get_mut(&tab_id) {
                    rt.auth.saved_cred = SavedCredStatus::Available;
                }
                let creds = SessionCredentials {
                    username: entry.username,
                    domain: entry.domain,
                    password: secret.password.clone(),
                    gateway_username: None,
                    gateway_password: None,
                };
                self.start_live_session(tab_id, &host, Some(creds), true);
            }
            Ok(_) | Err(CredentialError::NotFound | CredentialError::UnsupportedPlatform) => {
                if let Some(dlg) = self.auth_dialog.as_mut() {
                    dlg.error_banner = Some(format!(
                        "No password stored in {} for '{}' — edit it in the sidebar or enter manually.",
                        self.cred_store.backend_name(),
                        entry.name
                    ));
                }
            }
            Err(err) => {
                warn!(%err, cred_id = %credential_id, "Named credential lookup failed");
                if let Some(dlg) = self.auth_dialog.as_mut() {
                    dlg.error_banner = Some(format!(
                        "Failed to read '{}' from {}: {err}",
                        entry.name,
                        self.cred_store.backend_name()
                    ));
                }
            }
        }
    }

    fn apply_auth_dialog_outcome(&mut self, outcome: AuthDialogOutcome) {
        match outcome {
            AuthDialogOutcome::Submit(submission) => {
                let crate::dialogs::AuthSubmission {
                    tab_id,
                    mut host,
                    credentials,
                    remember,
                    save_as_reusable_name,
                    link_to_host,
                } = *submission;
                self.auth_dialog = None;
                let saved_ok = remember
                    && self.persist_submitted_credentials(
                        tab_id,
                        &mut host,
                        &credentials,
                        save_as_reusable_name,
                        link_to_host,
                    );
                self.start_live_session(tab_id, &host, Some(credentials), saved_ok);
            }
            AuthDialogOutcome::UseSavedCredential {
                tab_id,
                host,
                credential_id,
                link_to_host,
            } => {
                self.apply_saved_credential_pick(tab_id, *host, &credential_id, link_to_host);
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

    fn apply_cred_dialog_outcome(&mut self, outcome: CredEditorOutcome) {
        match outcome {
            CredEditorOutcome::Save {
                mut entry,
                new_password,
            } => {
                if entry.id.is_empty() {
                    entry.id = self.library.next_unique_credential_id(&entry.name);
                }
                let store_key = named_credential_key(&entry.id);
                if let Some(password) = new_password {
                    let secret = SecretCredential {
                        username: entry.username.clone(),
                        password,
                    };
                    if let Err(err) = self.cred_store.set(&store_key, &secret) {
                        warn!(%err, cred_id = %entry.id, "Failed to save reusable credential in OS store");
                        if let Some(dlg) = self.cred_dialog.as_mut() {
                            dlg.validation_error = Some(format!(
                                "Failed to save password in {}: {err}",
                                self.cred_store.backend_name()
                            ));
                        }
                        return;
                    }
                } else if let Ok(existing_secret) = self.cred_store.get(&store_key)
                    && existing_secret.username != entry.username
                {
                    // Keep CredMan's stored username in sync with metadata edits.
                    let updated = SecretCredential {
                        username: entry.username.clone(),
                        password: existing_secret.password.clone(),
                    };
                    let _ = self.cred_store.set(&store_key, &updated);
                }
                self.library.upsert_credential(entry);
                self.persist_library();
                self.cred_dialog = None;
            }
            CredEditorOutcome::Delete { cred_id } => {
                let store_key = named_credential_key(&cred_id);
                if let Err(err) = self.cred_store.delete(&store_key) {
                    debug!(%err, cred_id, "Unable to delete named credential from OS store");
                }
                if self.library.remove_credential(&cred_id).is_some() {
                    self.persist_library();
                }
                self.cred_dialog = None;
            }
            CredEditorOutcome::Cancel => {
                self.cred_dialog = None;
            }
        }
    }

    fn apply_host_dialog_outcome(&mut self, outcome: HostEditorOutcome) {
        self.host_dialog = None;
        match outcome {
            HostEditorOutcome::Save(entry) => {
                self.library.upsert_host(*entry);
                self.persist_library();
            }
            HostEditorOutcome::Delete { host_id } => {
                if self.library.remove_host(&host_id).is_some() {
                    self.persist_library();
                }
            }
            HostEditorOutcome::Cancel => {}
        }
    }

    fn apply_quick_switcher_action(&mut self, action: QuickSwitcherAction) {
        self.quick_switcher = None;
        match action {
            QuickSwitcherAction::ActivateTab(id) => self.switch_active_tab(id),
            QuickSwitcherAction::ConnectHost(host) => self.open_or_focus_host(*host),
            QuickSwitcherAction::Close => {}
        }
    }

    #[allow(clippy::too_many_lines)]
    fn apply_sidebar_actions(&mut self, sidebar: SidebarActions) -> bool {
        let mut needs_redraw = false;
        if let Some(width_px) = sidebar.sidebar_width_px {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let rounded = width_px.round().clamp(200.0, 440.0) as u32;
            if self
                .window_placement
                .sidebar_width
                .is_none_or(|prev| prev.abs_diff(rounded) >= 2)
            {
                self.window_placement.sidebar_width = Some(rounded);
            }
        }
        if let Some(target) = sidebar.quick_connect_target {
            self.window_placement.record_recent_quick_connect(&target);
            self.persist_window_placement();
        }
        if let Some(host) = sidebar.connect_host {
            self.open_or_focus_host(host);
            needs_redraw = true;
        }
        if let Some(host) = sidebar.connect_new_tab_host {
            self.open_live_tab(host);
            needs_redraw = true;
        }
        if let Some(folder) = sidebar.connect_folder {
            let hosts = self.library.hosts_in_folder(&folder);
            for host in hosts {
                self.open_or_focus_host(host);
            }
            needs_redraw = true;
        }
        if let Some((host_id, target_folder)) = sidebar.move_host_folder
            && self.library.move_host_to_folder(&host_id, &target_folder)
        {
            self.persist_library();
            needs_redraw = true;
        }
        if let Some(host_id) = sidebar.delete_host
            && self.library.remove_host(&host_id).is_some()
        {
            self.persist_library();
            needs_redraw = true;
        }
        if sidebar.open_certs_dialog {
            self.release_active_tab_inputs();
            self.restore_local_cursor();
            self.pointer_state.desktop_focused = false;
            self.certs_dialog.open();
            needs_redraw = true;
        }
        if sidebar.open_diagnostics_dialog {
            self.release_active_tab_inputs();
            self.restore_local_cursor();
            self.pointer_state.desktop_focused = false;
            self.diagnostics_dialog.open();
            needs_redraw = true;
        }
        if let Some(req) = sidebar.open_add_host {
            self.release_active_tab_inputs();
            self.restore_local_cursor();
            self.pointer_state.desktop_focused = false;
            let folders = self.library.all_folders();
            let creds = self.library.credentials.clone();
            let prefill = match req {
                crate::sidebar::AddHostRequest::Blank => None,
                crate::sidebar::AddHostRequest::Prefilled(entry) => Some(entry),
            };
            self.host_dialog = Some(HostEditorDialogState::new_add(
                prefill.as_deref(),
                folders,
                creds,
            ));
            needs_redraw = true;
        }
        if let Some(host_id) = sidebar.open_edit_host
            && let Some(entry) = self.library.host_by_id(&host_id).cloned()
        {
            self.release_active_tab_inputs();
            self.restore_local_cursor();
            self.pointer_state.desktop_focused = false;
            let folders = self.library.all_folders();
            let creds = self.library.credentials.clone();
            self.host_dialog = Some(HostEditorDialogState::new_edit(&entry, folders, creds));
            needs_redraw = true;
        }
        if sidebar.open_add_credential {
            self.release_active_tab_inputs();
            self.restore_local_cursor();
            self.pointer_state.desktop_focused = false;
            self.cred_dialog = Some(CredEditorDialogState::new_add(
                Self::os_store_supported(),
                self.cred_store.backend_name().to_owned(),
            ));
            needs_redraw = true;
        }
        if let Some(cred_id) = sidebar.open_edit_credential
            && let Some(entry) = self.library.credential_by_id(&cred_id).cloned()
        {
            self.release_active_tab_inputs();
            self.restore_local_cursor();
            self.pointer_state.desktop_focused = false;
            let linked_count = self.library.hosts_using_credential(&cred_id);
            let has_secret = self
                .cred_store
                .get(&named_credential_key(&cred_id))
                .is_ok_and(|s| !s.password.is_empty());
            self.cred_dialog = Some(CredEditorDialogState::new_edit(
                &entry,
                linked_count,
                Self::os_store_supported(),
                self.cred_store.backend_name().to_owned(),
                has_secret,
            ));
            needs_redraw = true;
        }
        if let Some(dir) = sidebar.add_watch_dir {
            if self.library.add_watch_dir(&dir) {
                self.persist_library();
                self.rdp_watcher
                    .set_dirs(self.library.rdp_watch_dirs.clone());
            } else {
                self.rdp_watcher.request_refresh();
            }
            needs_redraw = true;
        }
        if let Some(dir) = sidebar.remove_watch_dir
            && self.library.remove_watch_dir(&dir)
        {
            self.persist_library();
            self.rdp_watcher
                .set_dirs(self.library.rdp_watch_dirs.clone());
            needs_redraw = true;
        }
        if sidebar.refresh_watch_dirs {
            self.rdp_watcher.request_refresh();
            needs_redraw = true;
        }
        if sidebar.refresh_hyperv_vms {
            self.hyperv_state
                .request_refresh(None, Arc::clone(&self.wake_cb));
            needs_redraw = true;
        }
        if sidebar.open_quick_switcher {
            self.open_quick_switcher();
            needs_redraw = true;
        }
        needs_redraw
    }

    fn apply_folders_popover_actions(&mut self, folders: FoldersPopoverActions) -> bool {
        let mut needs_redraw = false;
        if let Some((tab_id, path, read_only)) = folders.add_folder {
            if let Some(handle) = self
                .tab_runtimes
                .get(&tab_id)
                .and_then(|rt| rt.handle.as_ref())
            {
                match handle.add_shared_folder(&path, read_only) {
                    Ok(_) => {
                        self.folders_popover.path_input.clear();
                        self.folders_popover.error_banner = None;
                    }
                    Err(err) => {
                        self.folders_popover.error_banner = Some(err.to_string());
                    }
                }
            } else {
                self.folders_popover.error_banner =
                    Some("Tab does not have an active session handle.".to_owned());
            }
            needs_redraw = true;
        }
        if let Some((tab_id, device_id)) = folders.remove_folder {
            if let Some(handle) = self
                .tab_runtimes
                .get(&tab_id)
                .and_then(|rt| rt.handle.as_ref())
            {
                match handle.remove_shared_folder(device_id) {
                    Ok(_) => {
                        self.folders_popover.error_banner = None;
                    }
                    Err(err) => {
                        self.folders_popover.error_banner = Some(err.to_string());
                    }
                }
            }
            needs_redraw = true;
        }
        needs_redraw
    }

    /// Advances any pending auto-reconnect countdowns and fires `responder.allow()` when ready.
    ///
    /// Returns `(triggered_any, next_tick_deadline)` so the event loop wakes cleanly once per second.
    fn tick_auto_reconnects(&mut self, now: Instant) -> (bool, Option<Instant>) {
        let mut ready_ids = Vec::new();
        let mut next_deadline: Option<Instant> = None;

        for (&tab_id, rt) in &self.tab_runtimes {
            if let Some(pending) = &rt.pending_reconnect {
                if now >= pending.auto_proceed_at {
                    ready_ids.push(tab_id);
                } else {
                    let tick_at = (now + Duration::from_secs(1)).min(pending.auto_proceed_at);
                    next_deadline = Some(match next_deadline {
                        Some(cur) => cur.min(tick_at),
                        None => tick_at,
                    });
                }
            }
        }

        let triggered = !ready_ids.is_empty();
        for tab_id in ready_ids {
            if let Some(rt) = self.tab_runtimes.get_mut(&tab_id)
                && let Some(pending) = rt.pending_reconnect.take()
            {
                rt.status_note = Some(format!(
                    "Auto-reconnecting (attempt {}/{})…",
                    pending.attempt, pending.max_attempts
                ));
                pending.responder.allow();
            }
        }

        (triggered, next_deadline)
    }

    fn apply_tab_wall_actions(&mut self, wall: TabWallActions) -> bool {
        let mut needs_redraw = false;
        if let Some(id) = wall.activate_tab {
            self.switch_active_tab(id);
            needs_redraw = true;
        }
        if let Some(id) = wall.close_tab {
            self.close_tab(id);
            needs_redraw = true;
        }
        if let Some((tab_id, force_prompt)) = wall.reconnect_tab
            && let Some(host) = self.workspace.tab(tab_id).map(|t| t.host.clone())
        {
            self.initiate_live_connect(tab_id, host, force_prompt, None);
            needs_redraw = true;
        }
        if wall.open_demo {
            self.open_demo_tab(None);
            needs_redraw = true;
        }
        if wall.open_quick_switcher {
            self.open_quick_switcher();
            needs_redraw = true;
        }
        if wall.exit_wall {
            self.set_tab_wall(false);
            needs_redraw = true;
        }
        needs_redraw
    }

    fn apply_fullscreen_bar_actions(&mut self, fs: FullscreenBarActions) -> bool {
        let mut needs_redraw = false;
        if let Some(id) = fs.activate_tab {
            self.switch_active_tab(id);
            needs_redraw = true;
        }
        if let Some(delta) = fs.cycle_tab {
            self.cycle_active_tab(delta);
            needs_redraw = true;
        }
        if fs.toggle_tab_wall {
            self.set_tab_wall(!self.workspace.tab_wall_open);
            needs_redraw = true;
        }
        if fs.open_quick_switcher {
            self.open_quick_switcher();
            needs_redraw = true;
        }
        if let Some(tab_id) = fs.send_ctrl_alt_del
            && let Some(rt) = self.tab_runtimes.get(&tab_id)
            && let Some(handle) = &rt.handle
        {
            let _ = handle.send_ctrl_alt_del();
            needs_redraw = true;
        }
        if fs.toggle_keyboard_grab {
            self.release_active_tab_inputs();
            self.workspace.keyboard_grabbed = !self.workspace.keyboard_grabbed;
            needs_redraw = true;
        }
        if fs.toggle_active_mute
            && let Some(id) = self.workspace.active_tab_id()
        {
            self.toggle_tab_mute(id);
            needs_redraw = true;
        }
        if fs.toggle_active_clipboard
            && let Some(id) = self.workspace.active_tab_id()
        {
            self.toggle_tab_clipboard(id);
            needs_redraw = true;
        }
        if fs.exit_fullscreen {
            self.set_fullscreen(false);
            needs_redraw = true;
        }
        if fs.toggle_pin {
            self.fullscreen_bar.toggle_pin(Instant::now());
            needs_redraw = true;
        }
        needs_redraw
    }

    fn toggle_theme(&mut self) {
        self.system_theme = match self.system_theme {
            SystemTheme::Dark => SystemTheme::Light,
            SystemTheme::Light => SystemTheme::Dark,
        };
        apply_rdptab_theme(&self.egui_ctx, self.system_theme);
        if let Some(hwnd) = self.owner_hwnd() {
            apply_native_window_chrome(hwnd, self.system_theme);
        }
        self.persist_window_placement();
    }

    #[allow(clippy::too_many_lines)]
    fn apply_ui_actions(&mut self, actions: UiFrameActions) -> bool {
        let mut needs_redraw = false;
        if let Some(id) = actions.activate_tab {
            self.switch_active_tab(id);
            needs_redraw = true;
        }
        if let Some(id) = actions.close_tab {
            self.close_tab(id);
            needs_redraw = true;
        }
        if let Some(keep_id) = actions.close_other_tabs {
            for id in self.workspace.other_tab_ids(keep_id) {
                self.close_tab(id);
            }
            needs_redraw = true;
        }
        if let Some(pivot_id) = actions.close_tabs_to_right {
            for id in self.workspace.tab_ids_to_right(pivot_id) {
                self.close_tab(id);
            }
            needs_redraw = true;
        }
        if let Some((from_id, to_id)) = actions.move_tab
            && self.workspace.move_tab(from_id, to_id)
        {
            needs_redraw = true;
        }
        if let Some(tab_id) = actions.duplicate_tab
            && let Some(host) = self.workspace.tab(tab_id).map(|t| t.host.clone())
        {
            self.open_live_tab(host);
            needs_redraw = true;
        }
        if let Some(tab_id) = actions.save_tab_to_library
            && let Some(mut host) = self.workspace.tab(tab_id).map(|t| t.host.clone())
        {
            host.id.clear();
            self.open_add_host_modal(Some(&host));
            needs_redraw = true;
        }
        if let Some(host_id) = actions.edit_saved_host
            && let Some(entry) = self.library.host_by_id(&host_id).cloned()
        {
            self.release_active_tab_inputs();
            self.restore_local_cursor();
            self.pointer_state.desktop_focused = false;
            let folders = self.library.all_folders();
            let creds = self.library.credentials.clone();
            self.host_dialog = Some(HostEditorDialogState::new_edit(&entry, folders, creds));
            needs_redraw = true;
        }
        if actions.open_diagnostics_dialog {
            self.release_active_tab_inputs();
            self.restore_local_cursor();
            self.pointer_state.desktop_focused = false;
            self.diagnostics_dialog.open();
            needs_redraw = true;
        }
        if let Some((tab_id, gain)) = actions.set_tab_audio_gain
            && let Some(rt) = self.tab_runtimes.get(&tab_id)
            && let Some(handle) = &rt.handle
        {
            handle.set_audio_gain(gain);
            needs_redraw = true;
        }
        if actions.open_demo {
            self.open_demo_tab(None);
            needs_redraw = true;
        }
        if actions.toggle_tab_wall {
            self.set_tab_wall(!self.workspace.tab_wall_open);
            needs_redraw = true;
        }
        if actions.toggle_fullscreen {
            self.set_fullscreen(!self.workspace.fullscreen);
            needs_redraw = true;
        }
        if actions.open_quick_switcher {
            self.open_quick_switcher();
            needs_redraw = true;
        }
        if actions.open_update_dialog {
            self.update_dialog.open_modal();
            needs_redraw = true;
        }
        if actions.open_settings_dialog {
            self.open_settings_modal();
            needs_redraw = true;
        }
        if actions.toggle_theme {
            self.toggle_theme();
            needs_redraw = true;
        }
        if let Some(host) = actions.connect_host {
            self.open_or_focus_host(host);
            needs_redraw = true;
        }
        if actions.open_add_host {
            self.open_add_host_modal(None);
            needs_redraw = true;
        }
        if actions.open_add_credential {
            self.open_add_credential_modal();
            needs_redraw = true;
        }
        if actions.cycle_audio_policy {
            self.cycle_audio_policy();
            needs_redraw = true;
        }
        if actions.cycle_clipboard_policy {
            self.cycle_clipboard_policy();
            needs_redraw = true;
        }
        if let Some(tab_id) = actions.toggle_tab_mute {
            self.toggle_tab_mute(tab_id);
            needs_redraw = true;
        }
        if let Some(tab_id) = actions.toggle_tab_keep_audio {
            self.toggle_tab_keep_audio(tab_id);
            needs_redraw = true;
        }
        if let Some(tab_id) = actions.toggle_tab_clipboard {
            self.toggle_tab_clipboard(tab_id);
            needs_redraw = true;
        }
        if let Some(tab_id) = actions.cycle_tab_clipboard_dir {
            self.cycle_tab_clipboard_direction(tab_id);
            needs_redraw = true;
        }
        if let Some(tab_id) = actions.toggle_folders_popover {
            self.release_active_tab_inputs();
            self.folders_popover.toggle(tab_id);
            needs_redraw = true;
        }
        if let Some((tab_id, mode)) = actions.set_scale_mode
            && let Some(tab) = self.workspace.tab_mut(tab_id)
        {
            tab.scale_mode = mode;
            if let Some(rt) = self.tab_runtimes.get_mut(&tab_id) {
                rt.last_requested_resize = None;
            }
            needs_redraw = true;
        }
        if let Some(tab_id) = actions.send_ctrl_alt_del
            && let Some(rt) = self.tab_runtimes.get(&tab_id)
            && let Some(handle) = &rt.handle
        {
            let _ = handle.send_ctrl_alt_del();
            needs_redraw = true;
        }
        if let Some((tab_id, force_prompt)) = actions.reconnect_tab
            && let Some(host) = self.workspace.tab(tab_id).map(|t| t.host.clone())
        {
            self.initiate_live_connect(tab_id, host, force_prompt, None);
            needs_redraw = true;
        }
        if let Some(endpoint) = actions.forget_creds {
            let _ = self.cred_store.delete(&endpoint);
            self.clear_saved_cred_flag_for_endpoint(&endpoint);
            needs_redraw = true;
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
            needs_redraw = true;
        }
        needs_redraw
    }

    #[allow(clippy::too_many_lines)]
    fn render_frame(&mut self, event_loop: &ActiveEventLoop) {
        let drain = self.drain_session_events();
        self.poll_tab_clipboards();
        let now = Instant::now();
        let (_, reconnect_deadline) = self.tick_auto_reconnects(now);
        if self.workspace.fullscreen || self.workspace.tab_wall_open {
            self.folders_popover.close();
        } else {
            self.folders_popover
                .sync_active_tab(self.workspace.active_tab_id());
        }
        let fs_hide_deadline = if self.workspace.fullscreen {
            self.fullscreen_bar.tick(now)
        } else {
            None
        };
        let mut combined_deadline = fs_hide_deadline;
        if let Some(dl) = reconnect_deadline {
            combined_deadline = Some(match combined_deadline {
                Some(cur) => cur.min(dl),
                None => dl,
            });
        }

        let owner_hwnd = self.owner_hwnd();
        let switcher_candidates = if self.quick_switcher.is_some() {
            Some(self.build_switcher_candidates())
        } else {
            None
        };
        let diag_snapshot = self
            .diagnostics_dialog
            .open
            .then(|| self.build_diagnostics_snapshot());
        let trust_store_snapshot = self.certs_dialog.open.then(|| {
            self.trust_store
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default()
        });
        let pinned_cert_count = self.trust_store.lock().map_or(0, |g| g.pins.len());
        let trust_store_path_display = self
            .trust_store_path
            .as_ref()
            .map(|p| p.display().to_string());
        let initial_sidebar_width = self.window_placement.resolved_sidebar_width();
        let recent_quick_connects = self.window_placement.recent_quick_connects.clone();
        let viewport_aspect = self.active_avail_rect.and_then(|r| {
            (r.width() > 32.0 && r.height() > 32.0).then_some(r.width() / r.height())
        });

        let modal_open_before_ui = self.has_modal_open();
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
        let mut sidebar_actions = SidebarActions::default();
        let mut folders_actions = FoldersPopoverActions::default();
        let mut tab_wall_actions = TabWallActions::default();
        let mut fs_bar_actions = FullscreenBarActions::default();
        let mut certs_actions = CertsDialogActions::default();
        let mut settings_actions = SettingsDialogActions::default();
        let config_dir_display = config_dir().map(|p| p.display().to_string());
        let settings_ctx = SettingsContext {
            version: env!("CARGO_PKG_VERSION"),
            include_prereleases: self.update_dialog.include_prereleases,
            pinned_cert_count,
            config_dir_display,
            owner_hwnd,
        };
        let mut confirm_quit_now = false;
        let mut confirm_close_pref_changed = false;
        let mut auth_outcome = None;
        let mut tls_decision = None;
        let mut host_outcome = None;
        let mut cred_outcome = None;
        let mut discover_hyperv_host = None;
        let mut switcher_action = None;
        let mut update_outcome = UpdateDialogOutcome::Continue;
        let mut new_draw_rect = None;
        let mut new_avail_rect = None;
        let palette = UiPalette::for_theme(self.system_theme);
        self.update_dialog.poll_background(&self.egui_ctx);
        let update_badge = self.update_dialog.top_bar_badge();

        #[allow(clippy::cast_possible_truncation)]
        let ppp = window.scale_factor() as f32;

        let folder_counts: HashMap<TabId, usize> = self
            .tab_runtimes
            .iter()
            .filter_map(|(&id, rt)| {
                let count = rt.handle.as_ref()?.shared_folder_count();
                (count > 0).then_some((id, count))
            })
            .collect();

        let active_meta = self.workspace.active_tab_id().and_then(|id| {
            let tab = self.workspace.tab(id)?;
            let rt = self.tab_runtimes.get(&id);
            Some(ActiveTabViewMeta {
                tab: tab.clone(),
                remote_size: rt.map_or((1280, 720), |r| r.remote_size),
                is_live_session: rt
                    .and_then(|r| r.handle.as_ref())
                    .is_some_and(SessionHandle::is_live),
                audio_gain: rt
                    .and_then(|r| r.handle.as_ref())
                    .map_or(1.0, SessionHandle::audio_gain),
                auth: rt.map_or_else(TabAuthMeta::default, |r| r.auth),
                status_note: rt.and_then(|r| r.status_note.clone()),
                pending_reconnect: rt.and_then(|r| r.pending_reconnect.as_ref()).map(|p| {
                    let rem = p.auto_proceed_at.saturating_duration_since(now);
                    PendingReconnectView {
                        attempt: p.attempt,
                        max_attempts: p.max_attempts,
                        remaining_secs: rem
                            .as_secs()
                            .saturating_add(u64::from(rem.subsec_nanos() > 0)),
                    }
                }),
                shared_folders: rt
                    .and_then(|r| r.handle.as_ref())
                    .map_or_else(Vec::new, SessionHandle::shared_folders),
                has_saved_creds: rt.is_some_and(|r| r.auth.saved_cred != SavedCredStatus::None),
            })
        });

        let wall_tiles: Vec<TabWallTileMeta> = if self.workspace.tab_wall_open {
            let active_id = self.workspace.active_tab_id();
            let gpu_res = gpu
                .egui_renderer
                .callback_resources
                .get::<DesktopGpuResources>();
            self.workspace
                .tabs()
                .iter()
                .map(|tab| {
                    let rt = self.tab_runtimes.get(&tab.id);
                    TabWallTileMeta {
                        tab: tab.clone(),
                        remote_size: rt.map_or((1280, 720), |r| r.remote_size),
                        has_gpu_frame: gpu_res.is_some_and(|res| res.stats(tab.id.0).is_some()),
                        is_live_session: rt
                            .and_then(|r| r.handle.as_ref())
                            .is_some_and(SessionHandle::is_live),
                        is_active: active_id == Some(tab.id),
                        shared_folder_count: folder_counts.get(&tab.id).copied().unwrap_or(0),
                        status_note: rt.and_then(|r| r.status_note.clone()),
                    }
                })
                .collect()
        } else {
            Vec::new()
        };

        let active_is_live_session = active_meta
            .as_ref()
            .is_some_and(|m| m.is_live_session && matches!(m.tab.status, TabStatus::Live { .. }));

        let full_output = self.egui_ctx.run_ui(raw_input, |root_ui| {
            if !self.workspace.fullscreen {
                render_tab_strip(
                    root_ui,
                    &mut self.sidebar_open,
                    &self.workspace,
                    &self.library,
                    &folder_counts,
                    &backend_label,
                    &adapter_name,
                    palette,
                    &update_badge,
                    &mut actions,
                );
            }

            if !self.workspace.fullscreen
                && !self.workspace.tab_wall_open
                && let Some(meta) = &active_meta
            {
                render_session_toolbar(
                    root_ui,
                    meta,
                    self.workspace.audio_policy,
                    self.workspace.clipboard_policy,
                    self.folders_popover.open_for_tab == Some(meta.tab.id),
                    &mut self.workspace.keyboard_grabbed,
                    palette,
                    &mut actions,
                );
            }

            if self.sidebar_open && !self.workspace.fullscreen {
                render_sidebar(
                    root_ui,
                    &self.library,
                    self.workspace.tabs(),
                    &self.rdp_snapshot,
                    &mut self.hyperv_state,
                    &mut self.sidebar_state,
                    initial_sidebar_width,
                    &recent_quick_connects,
                    pinned_cert_count,
                    owner_hwnd,
                    palette,
                    Some(&self.brand_icon),
                    &mut sidebar_actions,
                );
            }

            let (avail, draw) = render_central_area(
                root_ui,
                &self.workspace,
                &self.library,
                active_meta.as_ref(),
                &wall_tiles,
                &mut self.tab_wall_state,
                !modal_open_before_ui,
                viewport_aspect,
                ppp,
                &backend_label,
                &adapter_name,
                palette,
                &self.brand_icon,
                &mut actions,
                &mut tab_wall_actions,
            );
            new_avail_rect = avail;
            new_draw_rect = draw;

            if !self.workspace.fullscreen
                && !self.workspace.tab_wall_open
                && let Some(meta) = &active_meta
            {
                render_folders_popover(
                    root_ui.ctx(),
                    meta.tab.id,
                    &meta.tab.host.name,
                    meta.is_live_session,
                    &meta.shared_folders,
                    owner_hwnd,
                    &mut self.folders_popover,
                    &mut folders_actions,
                );
            }

            if self.workspace.fullscreen && !self.workspace.tab_wall_open {
                render_fullscreen_mini_bar(
                    root_ui.ctx(),
                    &mut self.fullscreen_bar,
                    self.workspace.tabs(),
                    self.workspace.active_tab_id(),
                    active_is_live_session,
                    self.workspace.keyboard_grabbed,
                    &mut fs_bar_actions,
                );
            } else {
                self.fullscreen_bar.bar_rect = None;
            }

            if let Some(auth) = self.auth_dialog.as_mut() {
                auth_outcome = auth.show(root_ui.ctx());
            }
            if let Some(tls) = self.tls_dialog.as_mut() {
                tls_decision = tls.show(root_ui.ctx());
            }
            if let Some(host_dlg) = self.host_dialog.as_mut() {
                host_outcome = host_dlg.show(
                    root_ui.ctx(),
                    owner_hwnd,
                    &self.hyperv_state,
                    &mut discover_hyperv_host,
                );
            }
            if let Some(cred_dlg) = self.cred_dialog.as_mut() {
                cred_outcome = cred_dlg.show(root_ui.ctx());
            }
            if let (Some(switcher), Some(cands)) =
                (self.quick_switcher.as_mut(), switcher_candidates.as_deref())
            {
                switcher_action = switcher.show(root_ui.ctx(), cands);
            }
            update_outcome =
                self.update_dialog
                    .show(root_ui.ctx(), owner_hwnd, palette, Some(&self.brand_icon));
            if let Some(store_snap) = trust_store_snapshot.as_ref() {
                certs_actions = self.certs_dialog.show(
                    root_ui.ctx(),
                    store_snap,
                    trust_store_path_display.as_deref(),
                    palette,
                );
            }
            if let Some(diag) = diag_snapshot.as_ref() {
                self.diagnostics_dialog.show(root_ui.ctx(), diag, palette);
            }
            if self.settings_dialog.open {
                settings_actions = self.settings_dialog.show(
                    root_ui.ctx(),
                    &mut self.window_placement,
                    &mut self.sidebar_open,
                    &settings_ctx,
                    palette,
                );
            }
            if self.confirm_close_open {
                let active_count = self.workspace.active_session_count();
                let (quit_clicked, pref_changed) = render_confirm_close_modal(
                    root_ui.ctx(),
                    active_count,
                    &mut self.confirm_close_open,
                    &mut self.window_placement.confirm_close_live_tabs,
                    palette,
                );
                confirm_quit_now = quit_clicked;
                confirm_close_pref_changed = pref_changed;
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
        if self.pointer_state.cursor_over_desktop
            && !modal_open_before_ui
            && !self.workspace.tab_wall_open
        {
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
        self.unflushed_frame_uploads = 0;

        // Schedule next wake if more session events are queued, egui requested a repaint,
        // or the fullscreen mini-bar / auto-reconnect countdown has a pending deadline.
        let mut next_deadline = combined_deadline;
        if drain.hit_limit {
            window.request_redraw();
        } else if let Some(root_vp) = viewport_output.get(&egui::ViewportId::ROOT) {
            if root_vp.repaint_delay.is_zero() {
                window.request_redraw();
            } else if let Some(egui_deadline) = Instant::now().checked_add(root_vp.repaint_delay) {
                next_deadline = Some(match next_deadline {
                    Some(cur) => cur.min(egui_deadline),
                    None => egui_deadline,
                });
            }
        }
        if let Some(deadline) = next_deadline {
            event_loop.set_control_flow(ControlFlow::WaitUntil(deadline));
        } else {
            event_loop.set_control_flow(ControlFlow::Wait);
        }

        let mut redraw = false;
        if let Some(outcome) = auth_outcome {
            self.apply_auth_dialog_outcome(outcome);
            redraw = true;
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
            redraw = true;
        }
        if let Some(host) = discover_hyperv_host {
            self.hyperv_state
                .request_refresh(Some(&host), Arc::clone(&self.wake_cb));
            redraw = true;
        }
        if let Some(outcome) = host_outcome {
            self.apply_host_dialog_outcome(outcome);
            redraw = true;
        }
        if let Some(outcome) = cred_outcome {
            self.apply_cred_dialog_outcome(outcome);
            redraw = true;
        }
        if let Some(sw_action) = switcher_action {
            self.apply_quick_switcher_action(sw_action);
            redraw = true;
        }
        if self.update_dialog.prefs_dirty {
            self.update_dialog.prefs_dirty = false;
            self.persist_window_placement();
            redraw = true;
        }
        match update_outcome {
            UpdateDialogOutcome::Continue => {}
            UpdateDialogOutcome::ExitForInstall => {
                self.update_dialog.open = false;
                self.persist_window_placement();
                self.shutdown_all_sessions();
                event_loop.exit();
                return;
            }
        }

        if let Some(dark) = settings_actions.theme_changed_to_dark {
            self.apply_theme(dark);
            redraw = true;
        }
        if let Some(policy) = settings_actions.audio_policy_changed {
            self.workspace.audio_policy = policy;
            self.sync_audio_arbitration();
            redraw = true;
        }
        if let Some(policy) = settings_actions.clipboard_policy_changed {
            self.workspace.clipboard_policy = policy;
            self.sync_clipboard_arbitration();
            redraw = true;
        }
        if settings_actions.update_prefs_changed {
            self.update_dialog.sync_prefs(
                self.window_placement.update_include_prereleases,
                self.window_placement.auto_check_updates,
                self.window_placement.custom_update_dir.as_deref(),
            );
            redraw = true;
        }
        if settings_actions.dirty {
            self.persist_window_placement();
            redraw = true;
        }
        if settings_actions.open_updates {
            self.settings_dialog.open = false;
            self.update_dialog.open_modal();
            redraw = true;
        }
        if settings_actions.open_certs {
            self.settings_dialog.open = false;
            self.certs_dialog.open();
            redraw = true;
        }
        if settings_actions.open_diagnostics {
            self.settings_dialog.open = false;
            self.diagnostics_dialog.open();
            redraw = true;
        }
        if let Some(endpoint) = certs_actions.revoke_endpoint {
            if let Ok(mut store) = self.trust_store.lock()
                && store.unpin(&endpoint)
            {
                drop(store);
                self.persist_trust_store();
            }
            redraw = true;
        }
        if certs_actions.revoke_all {
            if let Ok(mut store) = self.trust_store.lock() {
                store.pins.clear();
                drop(store);
                self.persist_trust_store();
            }
            redraw = true;
        }
        if confirm_close_pref_changed {
            self.persist_window_placement();
            redraw = true;
        }
        if confirm_quit_now {
            self.confirm_close_open = false;
            self.persist_window_placement();
            self.shutdown_all_sessions();
            event_loop.exit();
            return;
        }

        redraw |= self.apply_ui_actions(actions);
        redraw |= self.apply_sidebar_actions(sidebar_actions);
        redraw |= self.apply_folders_popover_actions(folders_actions);
        redraw |= self.apply_tab_wall_actions(tab_wall_actions);
        redraw |= self.apply_fullscreen_bar_actions(fs_bar_actions);
        self.sync_keyboard_grab_hook();
        if redraw {
            window.request_redraw();
        }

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

        let Some(win) = &self.window else {
            self.pointer_state.cursor_over_desktop = false;
            return;
        };
        #[allow(clippy::cast_possible_truncation)]
        let ppp = win.scale_factor().max(0.5) as f32;
        #[allow(clippy::cast_possible_truncation)]
        let lx = (position.x / f64::from(ppp)) as f32;
        #[allow(clippy::cast_possible_truncation)]
        let ly = (position.y / f64::from(ppp)) as f32;

        if self.workspace.fullscreen && !self.workspace.tab_wall_open && !self.has_modal_open() {
            let now = Instant::now();
            if self.fullscreen_bar.on_pointer_move(lx, ly, now) {
                win.request_redraw();
            }
            // Keep pointer events over the visible top mini-bar routed to `egui`, never remote RDP.
            if self.fullscreen_bar.contains_pointer(lx, ly) {
                self.pointer_state.cursor_over_desktop = false;
                return;
            }
        }

        let Some(active_id) = self.active_live_tab_id() else {
            self.pointer_state.cursor_over_desktop = false;
            return;
        };
        let Some(draw_rect) = self.active_draw_rect else {
            self.pointer_state.cursor_over_desktop = false;
            return;
        };
        let clip_rect = self.active_avail_rect.unwrap_or(draw_rect);
        let Some(rt) = self.tab_runtimes.get_mut(&active_id) else {
            self.pointer_state.cursor_over_desktop = false;
            return;
        };

        if let Some(remote_pos) =
            window_pos_to_remote_clipped(position, clip_rect, draw_rect, ppp, rt.remote_size)
        {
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
            // Re-check clipboard arbitration if this tab was constrained while another tab
            // owned the OS clipboard and a local/background app has since replaced it.
            self.sync_clipboard_arbitration();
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
    audio_gain: f32,
    auth: TabAuthMeta,
    status_note: Option<String>,
    pending_reconnect: Option<PendingReconnectView>,
    shared_folders: Vec<SharedFolderEntry>,
    has_saved_creds: bool,
}

#[derive(Default)]
#[allow(clippy::struct_excessive_bools)]
struct UiFrameActions {
    activate_tab: Option<TabId>,
    close_tab: Option<TabId>,
    close_other_tabs: Option<TabId>,
    close_tabs_to_right: Option<TabId>,
    move_tab: Option<(TabId, TabId)>,
    duplicate_tab: Option<TabId>,
    save_tab_to_library: Option<TabId>,
    edit_saved_host: Option<String>,
    connect_host: Option<HostEntry>,
    open_add_host: bool,
    open_add_credential: bool,
    open_demo: bool,
    toggle_tab_wall: bool,
    toggle_fullscreen: bool,
    toggle_theme: bool,
    open_quick_switcher: bool,
    open_update_dialog: bool,
    open_settings_dialog: bool,
    open_diagnostics_dialog: bool,
    cycle_audio_policy: bool,
    cycle_clipboard_policy: bool,
    toggle_tab_mute: Option<TabId>,
    toggle_tab_keep_audio: Option<TabId>,
    set_tab_audio_gain: Option<(TabId, f32)>,
    toggle_tab_clipboard: Option<TabId>,
    cycle_tab_clipboard_dir: Option<TabId>,
    toggle_folders_popover: Option<TabId>,
    set_scale_mode: Option<(TabId, ScaleMode)>,
    send_ctrl_alt_del: Option<TabId>,
    reconnect_tab: Option<(TabId, bool)>,
    forget_creds: Option<String>,
    auto_reconnect_decision: Option<(TabId, bool)>,
}

fn render_tab_strip_left_nav(
    ui: &mut egui::Ui,
    sidebar_open: &mut bool,
    tab_wall_open: bool,
    palette: UiPalette,
    actions: &mut UiFrameActions,
) {
    let hosts_btn = egui::Button::new(RichText::new("Hosts").strong().color(if *sidebar_open {
        Color32::WHITE
    } else {
        palette.text_secondary
    }))
    .fill(if *sidebar_open {
        palette.accent
    } else {
        palette.card_bg
    })
    .stroke(Stroke::new(
        1.0,
        if *sidebar_open {
            palette.accent_hover
        } else {
            palette.border_subtle
        },
    ))
    .corner_radius(CornerRadius::same(6));
    if ui
        .add(hosts_btn)
        .on_hover_text("Toggle host & credential sidebar")
        .clicked()
    {
        *sidebar_open = !*sidebar_open;
    }

    let wall_btn = egui::Button::new(RichText::new("Tab Wall").color(if tab_wall_open {
        Color32::WHITE
    } else {
        palette.text_secondary
    }))
    .fill(if tab_wall_open {
        palette.accent
    } else {
        palette.card_bg
    })
    .stroke(Stroke::new(
        1.0,
        if tab_wall_open {
            palette.accent_hover
        } else {
            palette.border_subtle
        },
    ))
    .corner_radius(CornerRadius::same(6));
    if ui
        .add(wall_btn)
        .on_hover_text("Live GPU thumbnail grid (Ctrl+Alt+G)")
        .clicked()
    {
        actions.toggle_tab_wall = true;
    }

    if ui
        .small_button(RichText::new("Ctrl+K").monospace().small())
        .on_hover_text("Fuzzy Quick Switcher (Ctrl+K)")
        .clicked()
    {
        actions.open_quick_switcher = true;
    }
    ui.separator();
}

#[allow(clippy::too_many_arguments)]
fn render_tab_strip(
    root_ui: &mut egui::Ui,
    sidebar_open: &mut bool,
    workspace: &TabWorkspace,
    library: &HostLibrary,
    folder_counts: &HashMap<TabId, usize>,
    backend_label: &str,
    adapter_name: &str,
    palette: UiPalette,
    update_badge: &UpdateTopBarBadge,
    actions: &mut UiFrameActions,
) {
    let strip_frame = egui::Frame::new()
        .fill(palette.chrome_bg)
        .stroke(Stroke::new(1.0, palette.border_subtle))
        .inner_margin(Margin::symmetric(10, 7));

    egui::Panel::top("tab_strip")
        .frame(strip_frame)
        .show(root_ui, |ui| {
            let mut right_actions = UiFrameActions::default();
            egui::Sides::new().shrink_left().show(
                ui,
                |ui| {
                    render_tab_strip_left_nav(
                        ui,
                        sidebar_open,
                        workspace.tab_wall_open,
                        palette,
                        actions,
                    );

                    let active_id = workspace.active_tab_id();
                    let total_tabs = workspace.tabs().len();
                    for (tab_idx, tab) in workspace.tabs().iter().enumerate() {
                        let is_active = !workspace.tab_wall_open && active_id == Some(tab.id);
                        let shared_count = folder_counts.get(&tab.id).copied().unwrap_or(0);
                        let is_saved_host =
                            !tab.host.id.is_empty() && library.host_by_id(&tab.host.id).is_some();
                        render_tab_strip_pill(
                            ui,
                            tab,
                            tab_idx,
                            total_tabs,
                            is_active,
                            is_saved_host,
                            workspace.audio_policy,
                            shared_count,
                            palette,
                            actions,
                        );
                    }

                    if ui
                        .small_button(RichText::new("+ Demo").color(palette.text_secondary))
                        .on_hover_text("Open an offline GPU dirty-rect demo tab")
                        .clicked()
                    {
                        actions.open_demo = true;
                    }
                },
                |ui| {
                    render_tab_strip_right_controls(
                        ui,
                        workspace,
                        backend_label,
                        adapter_name,
                        palette,
                        update_badge,
                        &mut right_actions,
                    );
                },
            );
            actions.open_update_dialog |= right_actions.open_update_dialog;
            actions.open_settings_dialog |= right_actions.open_settings_dialog;
            actions.toggle_theme |= right_actions.toggle_theme;
            actions.open_diagnostics_dialog |= right_actions.open_diagnostics_dialog;
            actions.cycle_clipboard_policy |= right_actions.cycle_clipboard_policy;
            actions.cycle_audio_policy |= right_actions.cycle_audio_policy;
        });
}

fn render_update_top_bar_button(
    ui: &mut egui::Ui,
    palette: UiPalette,
    badge: &UpdateTopBarBadge,
    actions: &mut UiFrameActions,
) {
    let (label, fill, stroke, text_color, hover) = match badge {
        UpdateTopBarBadge::Idle => (
            "Updates".to_owned(),
            palette.card_bg,
            palette.border_subtle,
            palette.text_secondary,
            "Check for RDPTab updates (GitHub Releases or configured local/SMB share)".to_owned(),
        ),
        UpdateTopBarBadge::Checking => (
            "Checking…".to_owned(),
            palette.card_bg,
            palette.border_strong,
            palette.text_secondary,
            "Checking for updates…".to_owned(),
        ),
        UpdateTopBarBadge::Available(ver) => (
            format!("Update v{ver}"),
            palette.warning_bg,
            palette.warning,
            palette.warning,
            format!("RDPTab v{ver} is available — click to review release notes and download"),
        ),
        UpdateTopBarBadge::Downloading(pct) => {
            let lbl = pct.map_or_else(
                || "Downloading…".to_owned(),
                |p| format!("Downloading {p}%"),
            );
            (
                lbl,
                palette.accent_soft_bg,
                palette.accent_glow,
                palette.accent_glow,
                "Downloading & verifying update in the background — click to view progress"
                    .to_owned(),
            )
        }
        UpdateTopBarBadge::ReadyToRestart(ver) => (
            "Restart to Update".to_owned(),
            palette.success_bg,
            palette.success,
            palette.success,
            format!("RDPTab v{ver} is SHA-256 verified and staged — click to restart and install"),
        ),
    };

    let btn = egui::Button::new(RichText::new(label).small().strong().color(text_color))
        .fill(fill)
        .stroke(Stroke::new(1.0, stroke))
        .corner_radius(CornerRadius::same(10));
    if ui.add(btn).on_hover_text(hover).clicked() {
        actions.open_update_dialog = true;
    }
}

#[allow(clippy::too_many_arguments)]
fn render_tab_strip_right_controls(
    ui: &mut egui::Ui,
    workspace: &TabWorkspace,
    backend_label: &str,
    adapter_name: &str,
    palette: UiPalette,
    update_badge: &UpdateTopBarBadge,
    actions: &mut UiFrameActions,
) {
    render_update_top_bar_button(ui, palette, update_badge, actions);

    if ui
        .small_button(
            RichText::new("Settings")
                .small()
                .color(palette.text_secondary),
        )
        .on_hover_text("Open Settings (Ctrl+,)")
        .clicked()
    {
        actions.open_settings_dialog = true;
    }

    let theme_label = if palette.is_dark { "Dark" } else { "Light" };
    if ui
        .small_button(
            RichText::new(theme_label)
                .small()
                .color(palette.text_secondary),
        )
        .on_hover_text("Toggle Obsidian Dark / Slate Light appearance")
        .clicked()
    {
        actions.toggle_theme = true;
    }

    let gpu_btn = egui::Button::new(
        RichText::new(backend_label)
            .monospace()
            .small()
            .color(palette.accent_glow),
    )
    .fill(palette.accent_soft_bg)
    .stroke(Stroke::new(1.0, palette.border_subtle))
    .corner_radius(CornerRadius::same(10));
    if ui
        .add(gpu_btn)
        .on_hover_text(format!(
            "{adapter_name} — click to open Diagnostics & Connection Inspector"
        ))
        .clicked()
    {
        actions.open_diagnostics_dialog = true;
    }

    let clip_color = match workspace.clipboard_policy {
        ClipboardPolicy::ActiveTabOnly => palette.accent_glow,
        ClipboardPolicy::Disabled => palette.danger,
    };
    if ui
        .small_button(
            RichText::new(format!("Clip: {}", workspace.clipboard_policy.label()))
                .small()
                .color(clip_color),
        )
        .on_hover_text(
            "Toggle global multi-tab clipboard arbitration (Active Tab <-> Disabled). Inactive tabs never open the OS clipboard.",
        )
        .clicked()
    {
        actions.cycle_clipboard_policy = true;
    }

    let policy_color = match workspace.audio_policy {
        AudioPolicy::ActiveTabOnly => palette.accent_glow,
        AudioPolicy::AllUnmutedTabs => palette.success,
        AudioPolicy::Muted => palette.danger,
    };
    if ui
        .small_button(
            RichText::new(format!("Audio: {}", workspace.audio_policy.label()))
                .small()
                .color(policy_color),
        )
        .on_hover_text(
            "Cycle multi-tab audio mode (Active Tab -> All Tabs -> Muted). Uses isolated per-tab software volume.",
        )
        .clicked()
    {
        actions.cycle_audio_policy = true;
    }

    if workspace.keyboard_grabbed {
        badge_frame(palette.warning_bg, palette.warning).show(ui, |ui| {
            ui.label(
                RichText::new("GRAB · Ctrl+Alt+Home")
                    .small()
                    .strong()
                    .color(palette.warning),
            );
        });
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn render_tab_strip_pill(
    ui: &mut egui::Ui,
    tab: &TabModel,
    tab_idx: usize,
    total_tabs: usize,
    is_active: bool,
    is_saved_host: bool,
    audio_policy: AudioPolicy,
    shared_folder_count: usize,
    palette: UiPalette,
    actions: &mut UiFrameActions,
) {
    let dot_color = match tab.status {
        TabStatus::Live { .. } => palette.success,
        TabStatus::AwaitingCredentials
        | TabStatus::AwaitingTlsTrust
        | TabStatus::Connecting
        | TabStatus::Reconnecting { .. } => palette.warning,
        TabStatus::Disconnected { .. } => palette.text_muted,
        TabStatus::Failed { .. } => palette.danger,
    };

    let (fill, stroke, title_color) = if is_active {
        (palette.accent, palette.accent_glow, Color32::WHITE)
    } else {
        (palette.card_bg, palette.border_subtle, palette.text_primary)
    };

    let frame_resp = egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, stroke))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::symmetric(9, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                ui.painter()
                    .circle_filled(dot_rect.center(), 4.0, dot_color);
                let title_resp = ui.add(
                    egui::Label::new(RichText::new(&tab.host.name).strong().color(title_color))
                        .sense(Sense::click_and_drag()),
                );
                if title_resp.clicked() {
                    actions.activate_tab = Some(tab.id);
                }
                if title_resp.middle_clicked() {
                    actions.close_tab = Some(tab.id);
                }
                if title_resp.drag_started() {
                    title_resp.dnd_set_drag_payload(tab.id);
                }
                title_resp
                    .on_hover_text(format!(
                        "{} · Drag to reorder · Middle-click to close · Right-click for menu",
                        tab.host.endpoint()
                    ))
                    .context_menu(|ui| {
                        if ui.button("Reconnect").clicked() {
                            actions.reconnect_tab = Some((tab.id, false));
                            ui.close();
                        }
                        if ui.button("Sign in with Different Account…").clicked() {
                            actions.reconnect_tab = Some((tab.id, true));
                            ui.close();
                        }
                        if ui.button("Duplicate Session").clicked() {
                            actions.duplicate_tab = Some(tab.id);
                            ui.close();
                        }
                        ui.separator();
                        if is_saved_host {
                            if ui.button("Edit Host…").clicked() {
                                actions.edit_saved_host = Some(tab.host.id.clone());
                                ui.close();
                            }
                        } else if ui.button("Save to Connections…").clicked() {
                            actions.save_tab_to_library = Some(tab.id);
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Close Tab").clicked() {
                            actions.close_tab = Some(tab.id);
                            ui.close();
                        }
                        if total_tabs > 1 && ui.button("Close Other Tabs").clicked() {
                            actions.close_other_tabs = Some(tab.id);
                            ui.close();
                        }
                        if tab_idx + 1 < total_tabs
                            && ui.button("Close Tabs to the Right").clicked()
                        {
                            actions.close_tabs_to_right = Some(tab.id);
                            ui.close();
                        }
                    });
                if tab.host.audio && tab.muted {
                    ui.label(
                        RichText::new("M")
                            .small()
                            .color(Color32::from_rgb(252, 165, 165)),
                    )
                    .on_hover_text("Tab audio muted");
                } else if tab.host.audio
                    && tab.audio_keep_playing
                    && audio_policy == AudioPolicy::ActiveTabOnly
                {
                    ui.label(
                        RichText::new("BG")
                            .small()
                            .color(Color32::from_rgb(110, 231, 183)),
                    )
                    .on_hover_text("Background audio enabled for this tab");
                }
                if tab.via_gateway {
                    ui.label(
                        RichText::new("GW")
                            .small()
                            .color(Color32::from_rgb(103, 232, 249)),
                    )
                    .on_hover_text(tab.host.gateway.as_deref().map_or_else(
                        || "Via RD Gateway".to_owned(),
                        |g| format!("Via RD Gateway: {g}"),
                    ));
                }
                if matches!(tab.host.transport, TransportKind::HyperVVmConnect { .. }) {
                    ui.label(
                        RichText::new("HV")
                            .small()
                            .color(Color32::from_rgb(196, 181, 253)),
                    )
                    .on_hover_text("Hyper-V VMConnect session");
                }
                if shared_folder_count > 0 {
                    ui.label(
                        RichText::new(format!("F:{shared_folder_count}"))
                            .small()
                            .color(Color32::from_rgb(251, 191, 36)),
                    )
                    .on_hover_text(format!(
                        "{shared_folder_count} local folder(s) shared via RDPDR"
                    ));
                }
                if tab.host.clipboard && !tab.clipboard_enabled {
                    ui.label(
                        RichText::new("C")
                            .small()
                            .color(Color32::from_rgb(252, 165, 165)),
                    )
                    .on_hover_text("Tab clipboard sync paused");
                }
                if tab_close_button(ui, is_active, palette)
                    .on_hover_text("Close tab (middle-click)")
                    .clicked()
                {
                    actions.close_tab = Some(tab.id);
                }
            });
        })
        .response;

    if let Some(dragged_id) = frame_resp.dnd_hover_payload::<TabId>()
        && *dragged_id != tab.id
    {
        let drop_x = frame_resp.rect.left() - 2.0;
        ui.painter().line_segment(
            [
                egui::Pos2::new(drop_x, frame_resp.rect.top()),
                egui::Pos2::new(drop_x, frame_resp.rect.bottom()),
            ],
            Stroke::new(2.5, palette.accent_glow),
        );
    }
    if let Some(dragged_id) = frame_resp.dnd_release_payload::<TabId>()
        && *dragged_id != tab.id
    {
        actions.move_tab = Some((*dragged_id, tab.id));
    }
}

fn render_audio_toolbar_controls(
    ui: &mut egui::Ui,
    tab: &TabModel,
    audio_gain: f32,
    audio_policy: AudioPolicy,
    actions: &mut UiFrameActions,
) {
    if !tab.host.audio {
        ui.label(RichText::new("Audio Off").small().weak())
            .on_hover_text("Audio redirection disabled in host settings");
        return;
    }

    if !tab.muted {
        let mut gain = audio_gain.clamp(0.0, 1.0);
        let pct = (gain * 100.0).round();
        let vol_label = if audio_policy == AudioPolicy::ActiveTabOnly && tab.audio_keep_playing {
            format!("{pct:.0}%·BG")
        } else {
            format!("{pct:.0}%")
        };
        ui.menu_button(RichText::new(vol_label).small(), |ui| {
            ui.set_min_width(185.0);
            ui.label(
                RichText::new(format!("Tab Volume ({pct:.0}%)"))
                    .small()
                    .strong(),
            );
            let resp = ui.add(egui::Slider::new(&mut gain, 0.0..=1.0).show_value(false));
            if resp.changed() {
                actions.set_tab_audio_gain = Some((tab.id, gain));
            }
            if audio_policy == AudioPolicy::ActiveTabOnly {
                ui.add_space(4.0);
                let mut keep_bg = tab.audio_keep_playing;
                if ui
                    .checkbox(&mut keep_bg, "Keep playing in background")
                    .changed()
                {
                    actions.toggle_tab_keep_audio = Some(tab.id);
                }
            }
        });
    }

    let mute_text = if tab.muted {
        RichText::new("Muted").color(Color32::from_rgb(252, 165, 165))
    } else {
        RichText::new("Audio")
    };
    if ui
        .selectable_label(tab.muted, mute_text)
        .on_hover_text("Toggle per-tab audio mute (lock-free software gain)")
        .clicked()
    {
        actions.toggle_tab_mute = Some(tab.id);
    }
}

fn format_session_status_text(meta: &ActiveTabViewMeta) -> String {
    match &meta.tab.status {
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
                let gw_label = match meta.tab.host.gateway.as_deref() {
                    Some(gw) => format!("Gateway ({gw})"),
                    None => "Gateway".to_owned(),
                };
                parts.push(gw_label);
            }
            if let TransportKind::HyperVVmConnect { enhanced_mode, .. } = &meta.tab.host.transport {
                parts.push(if *enhanced_mode {
                    "VMConnect (Enhanced)".to_owned()
                } else {
                    "VMConnect (Basic)".to_owned()
                });
            }
            if !meta.shared_folders.is_empty() {
                parts.push(format!("{} folder(s)", meta.shared_folders.len()));
            }
            if !meta.is_live_session {
                parts.push("Demo".to_owned());
            }
            parts.join(" · ")
        }
        TabStatus::Reconnecting { attempt } => {
            format!("Reconnecting (attempt {attempt})…")
        }
        TabStatus::Disconnected { reason } => format!("Disconnected: {reason}"),
        TabStatus::Failed { error } => format!("Failed: {error}"),
    }
}

fn render_clipboard_toolbar_controls(
    ui: &mut egui::Ui,
    tab: &TabModel,
    clipboard_policy: ClipboardPolicy,
    actions: &mut UiFrameActions,
) {
    if !tab.host.clipboard {
        ui.label(RichText::new("Clip Off").small().weak())
            .on_hover_text("Clipboard redirection disabled in host settings");
        return;
    }

    if clipboard_policy != ClipboardPolicy::Disabled
        && tab.clipboard_enabled
        && ui
            .small_button(tab.clipboard_direction.short_label())
            .on_hover_text(format!(
                "Clipboard direction: {} (click to cycle)",
                tab.clipboard_direction.description()
            ))
            .clicked()
    {
        actions.cycle_tab_clipboard_dir = Some(tab.id);
    }

    let disabled = !tab.clipboard_enabled || clipboard_policy == ClipboardPolicy::Disabled;
    let clip_text = if !tab.clipboard_enabled {
        RichText::new("Clip Off").color(Color32::from_rgb(252, 165, 165))
    } else if clipboard_policy == ClipboardPolicy::Disabled {
        RichText::new("Clip (Off)").weak()
    } else {
        RichText::new("Clip")
    };
    if ui
        .selectable_label(disabled, clip_text)
        .on_hover_text("Toggle per-tab clipboard synchronization")
        .clicked()
    {
        actions.toggle_tab_clipboard = Some(tab.id);
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn render_session_toolbar(
    root_ui: &mut egui::Ui,
    meta: &ActiveTabViewMeta,
    audio_policy: AudioPolicy,
    clipboard_policy: ClipboardPolicy,
    folders_popover_open: bool,
    keyboard_grabbed: &mut bool,
    palette: UiPalette,
    actions: &mut UiFrameActions,
) {
    let tab_id = meta.tab.id;
    egui::Panel::top("session_toolbar")
        .frame(
            egui::Frame::new()
                .fill(palette.sub_toolbar_bg)
                .stroke(Stroke::new(1.0, palette.border_subtle))
                .inner_margin(Margin::symmetric(10, 5)),
        )
        .show(root_ui, |ui| {
            ui.horizontal(|ui| {
                let status_text = format_session_status_text(meta);

                ui.label(RichText::new(meta.tab.host.endpoint()).small().strong());
                ui.separator();
                let max_status_w = (ui.available_width() - 780.0).max(96.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(max_status_w, ui.spacing().interact_size.y),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.set_clip_rect(ui.max_rect());
                        ui.add(
                            egui::Label::new(RichText::new(&status_text).small().weak()).truncate(),
                        )
                        .on_hover_text(&status_text);
                    },
                );

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("Fullscreen")
                        .on_hover_text("Borderless per-tab fullscreen (F11 / Ctrl+Alt+Enter)")
                        .clicked()
                    {
                        actions.toggle_fullscreen = true;
                    }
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
                    render_audio_toolbar_controls(
                        ui,
                        &meta.tab,
                        meta.audio_gain,
                        audio_policy,
                        actions,
                    );
                    ui.separator();
                    let folder_count = meta.shared_folders.len();
                    let folder_label = if folder_count == 0 {
                        RichText::new("Folders")
                    } else {
                        RichText::new(format!("Folders ({folder_count})"))
                            .color(Color32::from_rgb(251, 191, 36))
                    };
                    if ui
                        .selectable_label(folders_popover_open || folder_count > 0, folder_label)
                        .on_hover_text(
                            "Explicit opt-in & live hot-plug folder sharing (MS-RDPEFS \\\\tsclient)",
                        )
                        .clicked()
                    {
                        actions.toggle_folders_popover = Some(tab_id);
                    }
                    ui.separator();
                    render_clipboard_toolbar_controls(ui, &meta.tab, clipboard_policy, actions);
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

fn render_welcome_hero_card(
    ui: &mut egui::Ui,
    backend_label: &str,
    adapter_name: &str,
    palette: UiPalette,
    brand_icon: &TextureHandle,
    actions: &mut UiFrameActions,
) {
    egui::Frame::new()
        .fill(palette.chrome_bg)
        .stroke(Stroke::new(1.0, palette.border_subtle))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(22))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.image((brand_icon.id(), Vec2::splat(52.0)));
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("RDPTab")
                                .size(26.0)
                                .strong()
                                .color(palette.text_primary),
                        );
                        ui.add_space(4.0);
                        badge_frame(palette.accent_soft_bg, palette.border_strong).show(ui, |ui| {
                            ui.label(
                                RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                                    .monospace()
                                    .small()
                                    .color(palette.accent_glow),
                            );
                        });
                        badge_frame(palette.success_bg, palette.success).show(ui, |ui| {
                            ui.label(
                                RichText::new(format!("{backend_label} · {adapter_name}"))
                                    .small()
                                    .color(palette.success),
                            );
                        });
                    });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Native GPU tabbed RDP & Hyper-V VMConnect — zero plaintext passwords, strict TLS TOFU, and per-tab audio & clipboard isolation.",
                        )
                        .color(palette.text_secondary),
                    );
                });
            });

            ui.add_space(16.0);
            ui.horizontal_wrapped(|ui| {
                if ui.add(primary_button("+ Add Host", palette)).clicked() {
                    actions.open_add_host = true;
                }
                if ui.button("+ Add Credential").clicked() {
                    actions.open_add_credential = true;
                }
                if ui.button("Quick Switcher (Ctrl+K)").clicked() {
                    actions.open_quick_switcher = true;
                }
                if ui
                    .button(RichText::new("Offline GPU Demo").color(palette.text_secondary))
                    .clicked()
                {
                    actions.open_demo = true;
                }
            });
        });
}

fn render_welcome_dashboard(
    ui: &mut egui::Ui,
    library: &HostLibrary,
    backend_label: &str,
    adapter_name: &str,
    palette: UiPalette,
    brand_icon: &TextureHandle,
    actions: &mut UiFrameActions,
) {
    egui::ScrollArea::vertical()
        .id_salt("welcome_dashboard_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let max_w = 820.0_f32.min((ui.available_width() - 48.0).max(320.0));
            let side_pad = ((ui.available_width() - max_w) * 0.5).max(16.0);
            ui.add_space(36.0);

            ui.horizontal(|ui| {
                ui.add_space(side_pad);
                ui.vertical(|ui| {
                    ui.set_width(max_w);
                    render_welcome_hero_card(
                        ui,
                        backend_label,
                        adapter_name,
                        palette,
                        brand_icon,
                        actions,
                    );

                    if !library.hosts.is_empty() {
                        ui.add_space(22.0);
                        ui.label(
                            RichText::new(format!("QUICK LAUNCH ({})", library.hosts.len()))
                                .small()
                                .strong()
                                .color(palette.text_muted),
                        );
                        ui.add_space(8.0);
                        render_welcome_host_cards(ui, library, max_w, palette, actions);
                    }

                    ui.add_space(22.0);
                    render_welcome_shortcuts_strip(ui, palette);
                    ui.add_space(24.0);
                });
            });
        });
}

fn render_welcome_host_card(
    ui: &mut egui::Ui,
    library: &HostLibrary,
    host: &HostEntry,
    card_w: f32,
    palette: UiPalette,
    actions: &mut UiFrameActions,
) {
    let cred_name = host
        .credential_id
        .as_deref()
        .and_then(|id| library.credential_by_id(id))
        .map(|c| c.name.as_str());
    let kind_badge = match host.transport {
        TransportKind::Standard => "RDP",
        TransportKind::HyperVVmConnect { .. } => "Hyper-V",
    };

    let frame_resp = egui::Frame::new()
        .fill(palette.card_bg)
        .stroke(Stroke::new(1.0, palette.border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            let inner_w = (card_w - 30.0).max(120.0);
            ui.allocate_ui_with_layout(
                Vec2::new(inner_w, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(inner_w);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&host.name)
                                .size(15.0)
                                .strong()
                                .color(palette.text_primary),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            badge_frame(palette.accent_soft_bg, palette.border_subtle).show(
                                ui,
                                |ui| {
                                    ui.label(
                                        RichText::new(kind_badge)
                                            .small()
                                            .color(palette.accent_glow),
                                    );
                                },
                            );
                        });
                    });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(host.endpoint())
                            .monospace()
                            .small()
                            .color(palette.text_secondary),
                    );
                    ui.add_space(4.0);
                    if let Some(cn) = cred_name {
                        ui.label(
                            RichText::new(format!("Cred: {cn}"))
                                .small()
                                .color(palette.accent_glow),
                        );
                    } else if let Some(u) = &host.username {
                        ui.label(RichText::new(u).small().color(palette.text_muted));
                    } else {
                        ui.label(
                            RichText::new("Prompt / Saved CredMan")
                                .small()
                                .color(palette.text_muted),
                        );
                    }
                    ui.add_space(12.0);
                    if ui
                        .add_sized(Vec2::new(inner_w, 28.0), primary_button("Connect", palette))
                        .on_hover_text(format!("Open RDP tab for {}", host.endpoint()))
                        .clicked()
                    {
                        actions.connect_host = Some(host.clone());
                    }
                },
            );
        });
    if frame_resp
        .response
        .interact(Sense::click())
        .double_clicked()
    {
        actions.connect_host = Some(host.clone());
    }
}

fn render_welcome_host_cards(
    ui: &mut egui::Ui,
    library: &HostLibrary,
    max_w: f32,
    palette: UiPalette,
    actions: &mut UiFrameActions,
) {
    let cols = if max_w >= 720.0 {
        3
    } else if max_w >= 460.0 {
        2
    } else {
        1
    };
    let gap = 12.0;
    #[allow(clippy::cast_precision_loss)]
    let card_w = ((max_w - gap * (cols as f32 - 1.0)) / cols as f32).floor();

    for row in library.hosts.chunks(cols) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for host in row {
                render_welcome_host_card(ui, library, host, card_w, palette, actions);
            }
        });
        ui.add_space(gap);
    }
}

fn render_welcome_shortcuts_strip(ui: &mut egui::Ui, palette: UiPalette) {
    egui::Frame::new()
        .fill(palette.sub_toolbar_bg)
        .stroke(Stroke::new(1.0, palette.border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(14.0, 6.0);
                for (keys, desc) in [
                    ("Ctrl+K", "Quick Switcher"),
                    ("Ctrl+Alt+G", "Live Tab Wall"),
                    ("F11", "Borderless Fullscreen"),
                    ("Ctrl+Alt+Home", "Grab / Release Keys"),
                ] {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        badge_frame(palette.card_bg, palette.border_strong).show(ui, |ui| {
                            ui.label(
                                RichText::new(keys)
                                    .monospace()
                                    .small()
                                    .color(palette.accent_glow),
                            );
                        });
                        ui.label(RichText::new(desc).small().color(palette.text_secondary));
                    });
                }
            });
        });
}

#[allow(clippy::too_many_arguments)]
fn render_central_area(
    root_ui: &mut egui::Ui,
    workspace: &TabWorkspace,
    library: &HostLibrary,
    active_meta: Option<&ActiveTabViewMeta>,
    wall_tiles: &[TabWallTileMeta],
    tab_wall_state: &mut TabWallState,
    allow_wall_keyboard_nav: bool,
    viewport_aspect: Option<f32>,
    pixels_per_point: f32,
    backend_label: &str,
    adapter_name: &str,
    palette: UiPalette,
    brand_icon: &TextureHandle,
    actions: &mut UiFrameActions,
    tab_wall_actions: &mut TabWallActions,
) -> (Option<Rect>, Option<Rect>) {
    let mut avail_out = None;
    let mut draw_out = None;

    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(palette.canvas_bg))
        .show(root_ui, |ui| {
            if workspace.tabs().is_empty() {
                render_welcome_dashboard(
                    ui,
                    library,
                    backend_label,
                    adapter_name,
                    palette,
                    brand_icon,
                    actions,
                );
                return;
            }

            if workspace.tab_wall_open {
                render_tab_wall(
                    ui,
                    wall_tiles,
                    tab_wall_state,
                    allow_wall_keyboard_nav,
                    viewport_aspect,
                    palette,
                    tab_wall_actions,
                );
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
    pending: PendingReconnectView,
    actions: &mut UiFrameActions,
) {
    egui::Frame::new()
        .fill(Color32::from_rgb(120, 53, 15))
        .inner_margin(Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "Session interrupted — auto-reconnecting (attempt {}/{}) in {}s…",
                        pending.attempt, pending.max_attempts, pending.remaining_secs
                    ))
                    .color(Color32::WHITE),
                );
                if ui.button("Retry Now").clicked() {
                    actions.auto_reconnect_decision = Some((active_id, true));
                }
                if ui.button("Cancel").clicked() {
                    actions.auto_reconnect_decision = Some((active_id, false));
                }
            });
        });
}

#[allow(clippy::too_many_lines)]
fn render_active_tab_body(
    ui: &mut egui::Ui,
    meta: &ActiveTabViewMeta,
    pixels_per_point: f32,
    actions: &mut UiFrameActions,
) -> (Option<Rect>, Option<Rect>) {
    let active_id = meta.tab.id;

    if let Some(pending) = meta.pending_reconnect {
        render_auto_reconnect_banner(ui, active_id, pending, actions);
    }

    match &meta.tab.status {
        TabStatus::Live { .. } => {
            let avail = ui.available_rect_before_wrap();
            if meta.tab.scale_mode == ScaleMode::OneToOne {
                let ppp = pixels_per_point.max(0.5);
                let content_w = f32::from(meta.remote_size.0.max(1)) / ppp;
                let content_h = f32::from(meta.remote_size.1.max(1)) / ppp;
                if content_w > avail.width() + 1.0 || content_h > avail.height() + 1.0 {
                    let mut draw_rect = avail;
                    let scroll_out = egui::ScrollArea::both()
                        .id_salt(("rdp_1to1_scroll", active_id.0))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let (rect, _) = ui.allocate_exact_size(
                                Vec2::new(content_w, content_h),
                                Sense::hover(),
                            );
                            draw_rect = rect;
                            let clip = ui.clip_rect().intersect(avail);
                            if let Some((visible, uv_rect)) =
                                compute_visible_blit_and_uv(clip, rect)
                            {
                                let nearest =
                                    is_pixel_exact_match(rect, pixels_per_point, meta.remote_size);
                                ui.painter().add(egui_wgpu::Callback::new_paint_callback(
                                    visible,
                                    DesktopBlitCallback {
                                        tab_id: active_id.0,
                                        uv_rect,
                                        nearest,
                                    },
                                ));
                            }
                        });
                    let visible_clip = scroll_out.inner_rect.intersect(avail);
                    return (Some(visible_clip), Some(draw_rect));
                }
            }

            let draw = compute_viewport_draw_rect(
                avail,
                meta.remote_size,
                meta.tab.scale_mode,
                pixels_per_point,
            );
            if let Some((visible, uv_rect)) = compute_visible_blit_and_uv(avail, draw) {
                let nearest = is_pixel_exact_match(draw, pixels_per_point, meta.remote_size);
                ui.painter().add(egui_wgpu::Callback::new_paint_callback(
                    visible,
                    DesktopBlitCallback {
                        tab_id: active_id.0,
                        uv_rect,
                        nearest,
                    },
                ));
            }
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
                    _ => meta
                        .status_note
                        .clone()
                        .unwrap_or_else(|| format!("Connecting to {}…", meta.tab.host.endpoint())),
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
                let max_err_w = (ui.available_width() - 64.0).clamp(240.0, 680.0);
                ui.allocate_ui(Vec2::new(max_err_w, 0.0), |ui| {
                    ui.add(egui::Label::new(RichText::new(error).small()).wrap());
                });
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
            gpu.queue.submit(std::iter::empty());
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
            gpu.queue.submit(std::iter::empty());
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

    gpu.queue.submit(
        user_cmds
            .into_iter()
            .chain(std::iter::once(encoder.finish())),
    );
    gpu.queue.present(surface_texture);

    for id in textures_delta.free.drain() {
        gpu.egui_renderer.free_texture(&id);
    }
    textures_delta.clear();
}

fn host_search_fields(host: &HostEntry) -> Vec<String> {
    let mut fields = vec![host.address.clone(), host.folder.clone()];
    if let Some(u) = &host.username {
        fields.push(u.clone());
    }
    if let Some(gw) = &host.gateway {
        fields.push(gw.clone());
    }
    fields.extend(host.tags.iter().cloned());
    fields
}

fn build_winit_custom_cursor(
    event_loop: &ActiveEventLoop,
    bmp: &PointerBitmap,
) -> Option<CustomCursor> {
    if bmp.width == 0 || bmp.height == 0 {
        return None;
    }
    let expected = usize::from(bmp.width)
        .checked_mul(usize::from(bmp.height))?
        .checked_mul(4)?;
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

fn load_saved_window_placement(path: Option<&std::path::Path>) -> Option<WindowPlacement> {
    let path = path?;
    match WindowPlacement::load_from_file(path) {
        Ok(saved) => saved,
        Err(err) => {
            warn!(%err, path = %path.display(), "Failed to load window_state.toml; using default window size");
            None
        }
    }
}

fn build_initial_window_attributes(
    event_loop: &ActiveEventLoop,
    saved_placement: Option<WindowPlacement>,
    sidebar_open: &mut bool,
) -> (WindowAttributes, bool) {
    let mut attrs = WindowAttributes::default()
        .with_title("RDPTab")
        // On Windows, keep the window hidden until DWM chrome, PE resource icons,
        // and Shell AppUserModelID/RelaunchIconResource properties are stamped on
        // the HWND so Explorer's taskbar never snapshots a generic fallback icon.
        .with_visible(!cfg!(windows));
    #[cfg(windows)]
    {
        if let Ok(res_icon) = Icon::from_resource(1, None) {
            attrs = attrs
                .with_window_icon(Some(res_icon.clone()))
                .with_taskbar_icon(Some(res_icon));
        }
    }
    #[cfg(not(windows))]
    {
        let window_icon = Icon::from_rgba(
            include_bytes!("../../../packaging/assets/rdptab-64.rgba").to_vec(),
            64,
            64,
        )
        .ok();
        attrs = attrs.with_window_icon(window_icon);
    }

    let mut restore_maximized = false;
    if let Some(saved) = saved_placement {
        let monitors: Vec<MonitorRect> = event_loop
            .available_monitors()
            .map(|m| {
                let pos = m.position();
                let sz = m.size();
                MonitorRect {
                    x: pos.x,
                    y: pos.y,
                    width: sz.width,
                    height: sz.height,
                }
            })
            .collect();
        let resolved = saved.resolve_for_monitors(&monitors);
        *sidebar_open = resolved.sidebar_open;
        attrs = attrs.with_inner_size(PhysicalSize::new(resolved.width, resolved.height));
        if cfg!(windows) {
            // Defer maximization until after hidden icon/shell-property setup so
            // winit does not trigger an early `SW_MAXIMIZE` before `ShowWindow`.
            restore_maximized = resolved.maximized;
        } else {
            attrs = attrs.with_maximized(resolved.maximized);
        }
        if let Some((x, y)) = resolved.position {
            attrs = attrs.with_position(PhysicalPosition::new(x, y));
        }
    } else {
        attrs = attrs.with_inner_size(LogicalSize::new(1360.0, 820.0));
    }

    (attrs, restore_maximized)
}

impl ApplicationHandler<UiWake> for RdpTabApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let saved = self.saved_window_placement.take();
        let (attrs, restore_maximized) =
            build_initial_window_attributes(event_loop, saved, &mut self.sidebar_open);

        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(err) => {
                let msg = format!("failed to create native application window: {err}");
                tracing::error!("{msg}");
                self.fatal_startup_error = Some(msg);
                event_loop.exit();
                return;
            }
        };

        let resumed_start = Instant::now();
        if let Ok(handle) = window.window_handle()
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            apply_native_window_chrome(win32.hwnd.get(), self.system_theme);
            apply_native_window_icon(win32.hwnd.get());
            apply_native_window_shell_properties(win32.hwnd.get(), "BlueBlock.RDPTab");
        }

        // Reveal the dark-brushed, icon-stamped native window immediately before DX12/GPU
        // initialization so startup feels instantaneous with zero white flash, and so
        // maximized windows report their final extent before swapchain configuration.
        #[cfg(windows)]
        {
            if restore_maximized {
                window.set_maximized(true);
            }
            window.set_visible(true);
        }
        #[cfg(not(windows))]
        {
            let _ = restore_maximized;
        }
        let visible_ms = resumed_start.elapsed().as_millis();

        let gpu_start = Instant::now();
        let gpu = match GpuState::new(&window) {
            Ok(g) => g,
            Err(err) => {
                let msg = format!("GPU initialization failed: {err}");
                tracing::error!("{msg}");
                self.fatal_startup_error = Some(msg);
                event_loop.exit();
                return;
            }
        };
        tracing::info!(
            visible_ms,
            gpu_init_ms = gpu_start.elapsed().as_millis(),
            backend = %gpu.backend_label,
            adapter = %gpu.adapter_name,
            "RDPTab window and GPU initialized"
        );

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
        self.record_window_placement();

        self.restore_previous_sessions();
        self.startup_restore_done = true;

        let initial_hosts = self.options.initial_hosts.clone();
        for host in initial_hosts {
            self.open_or_focus_host(host);
        }
        for _ in 0..self.options.demo_tabs {
            self.open_demo_tab(None);
        }
        self.record_window_placement();
        if let Some(win) = &self.window {
            win.request_redraw();
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: UiWake) {
        // Always drain `event_rx` here so background tabs using `DesktopUpdate`
        // (`DropPolicy::MustDeliver`) never backpressure-stall when the window is
        // minimized or occluded and `RedrawRequested` is throttled by the OS.
        let outcome = self.drain_session_events();
        let is_minimized = self
            .window
            .as_ref()
            .and_then(|w| w.is_minimized())
            .unwrap_or(false);

        if self.unflushed_frame_uploads > 0
            && (is_minimized || self.unflushed_frame_uploads >= UNFLUSHED_UPLOAD_FLUSH_THRESHOLD)
        {
            self.flush_pending_gpu_uploads();
        }

        if let Some(win) = &self.window
            && !is_minimized
            && (outcome.processed > 0 || outcome.hit_limit)
        {
            win.request_redraw();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.drain_keyboard_hook();
        if self.drain_single_instance_ipc() > 0
            && let Some(win) = &self.window
        {
            win.request_redraw();
        }
        self.poll_tab_clipboards();
        let (reconnected, reconnect_deadline) = self.tick_auto_reconnects(Instant::now());
        if reconnected && let Some(win) = &self.window {
            win.request_redraw();
        } else if let Some(deadline) = reconnect_deadline {
            match event_loop.control_flow() {
                ControlFlow::Poll => {}
                ControlFlow::WaitUntil(cur) if cur <= deadline => {}
                _ => event_loop.set_control_flow(ControlFlow::WaitUntil(deadline)),
            }
        }
        #[cfg(target_os = "macos")]
        if self.tab_runtimes.values().any(|rt| rt.clipboard.is_some())
            && let Some(poll_deadline) =
                Instant::now().checked_add(std::time::Duration::from_millis(250))
        {
            match event_loop.control_flow() {
                ControlFlow::Poll => {}
                ControlFlow::WaitUntil(cur) if cur <= poll_deadline => {}
                _ => event_loop.set_control_flow(ControlFlow::WaitUntil(poll_deadline)),
            }
        }
        if self.workspace.fullscreen {
            let was_visible = self.fullscreen_bar.visible;
            let next_deadline = self.fullscreen_bar.tick(Instant::now());
            if was_visible != self.fullscreen_bar.visible {
                if let Some(win) = &self.window {
                    win.request_redraw();
                }
            } else if let Some(deadline) = next_deadline {
                match event_loop.control_flow() {
                    ControlFlow::Poll => {}
                    ControlFlow::WaitUntil(cur) if cur <= deadline => {}
                    _ => event_loop.set_control_flow(ControlFlow::WaitUntil(deadline)),
                }
            }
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
                if self.window_placement.confirm_close_live_tabs
                    && self.workspace.active_session_count() > 0
                    && !self.confirm_close_open
                {
                    self.release_active_tab_inputs();
                    self.restore_local_cursor();
                    self.pointer_state.desktop_focused = false;
                    self.confirm_close_open = true;
                    self.sync_keyboard_grab_hook();
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }
                self.persist_window_placement();
                self.shutdown_all_sessions();
                event_loop.exit();
            }
            WindowEvent::DroppedFile(path) => {
                let is_rdp = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("rdp"));
                if is_rdp {
                    self.open_rdp_file_path(&path);
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                }
            }
            WindowEvent::Moved(_) => {
                self.record_window_placement();
            }
            WindowEvent::Resized(new_size) => {
                if let Some(gpu) = self.gpu.as_mut() {
                    gpu.resize(new_size.width, new_size.height);
                }
                self.record_window_placement();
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
    fn intercept_remote_input(
        &mut self,
        event_loop: &ActiveEventLoop,
        event: &WindowEvent,
    ) -> bool {
        match event {
            WindowEvent::ModifiersChanged(mods) => {
                self.modifiers = mods.state();
                if self.should_forward_keyboard()
                    && let Some(active_id) = self.active_live_tab_id()
                    && let Some(rt) = self.tab_runtimes.get_mut(&active_id)
                    && let Some(handle) = &rt.handle
                {
                    handle.send_input_ops(
                        &mut rt.input_state,
                        modifier_ops_with_hook(mods.state(), self.hook_win_down != 0),
                    );
                }
                false
            }
            WindowEvent::Focused(true) => {
                self.window_focused = true;
                self.sync_clipboard_arbitration();
                self.sync_keyboard_grab_hook();
                false
            }
            WindowEvent::Focused(false) => {
                self.window_focused = false;
                self.hook_win_down = 0;
                self.physical_mods.clear();
                self.release_active_tab_inputs();
                self.restore_local_cursor();
                self.sync_keyboard_grab_hook();
                false
            }
            WindowEvent::CursorLeft { .. } => {
                self.pointer_state.cursor_over_desktop = false;
                self.restore_local_cursor();
                false
            }
            WindowEvent::KeyboardInput { event: key_ev, .. } => self.handle_keyboard_input(key_ev),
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

        if !self.has_modal_open() && key_ev.state == ElementState::Pressed && !key_ev.repeat {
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

fn render_confirm_close_modal(
    ctx: &egui::Context,
    active_count: usize,
    open: &mut bool,
    confirm_pref: &mut bool,
    palette: UiPalette,
) -> (bool, bool) {
    let mut quit_now = false;
    let mut pref_changed = false;
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        *open = false;
        return (false, false);
    }
    let mut keep_open = *open;
    let mut cancel_clicked = false;
    egui::Window::new("Disconnect Active Sessions?")
        .open(&mut keep_open)
        .collapsible(false)
        .resizable(false)
        .default_width(380.0)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            let noun = if active_count == 1 {
                "active RDP session"
            } else {
                "active RDP sessions"
            };
            ui.label(
                RichText::new(format!(
                    "You have {active_count} {noun}. Disconnect and quit RDPTab?"
                ))
                .color(palette.text_primary),
            );
            ui.add_space(10.0);
            if ui
                .checkbox(
                    confirm_pref,
                    "Ask before closing when live sessions are open",
                )
                .changed()
            {
                pref_changed = true;
            }
            ui.add_space(12.0);
            ui.separator();
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let quit_btn = egui::Button::new(
                        RichText::new("Disconnect & Quit")
                            .strong()
                            .color(Color32::WHITE),
                    )
                    .fill(palette.danger)
                    .corner_radius(CornerRadius::same(6));
                    if ui.add(quit_btn).clicked() {
                        quit_now = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel_clicked = true;
                    }
                });
            });
        });
    *open = keep_open && !cancel_clicked;
    (quit_now, pref_changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_coalescer_deduplicates_until_drain_begins() {
        let coalescer = WakeCoalescer::default();
        assert!(coalescer.request_wake());
        assert!(!coalescer.request_wake());
        assert!(!coalescer.request_wake());

        coalescer.begin_drain();
        assert!(coalescer.request_wake());
        assert!(!coalescer.request_wake());
    }

    #[test]
    fn surface_extent_clamps_to_device_limit_and_allows_4k_when_supported() {
        // Real DX12/Metal/Vulkan adapters report >= 8192/16384px max 2D texture dimensions.
        let limits = wgpu::Limits::downlevel_defaults().using_resolution(wgpu::Limits::default());
        assert!(limits.max_texture_dimension_2d >= 8192);
        assert_eq!(
            clamp_surface_extent(2858, 1489, limits.max_texture_dimension_2d),
            (2858, 1489)
        );
        assert_eq!(
            clamp_surface_extent(3840, 2160, limits.max_texture_dimension_2d),
            (3840, 2160)
        );
        // On a constrained 2048px fallback device, clamping prevents `Surface::configure` panics.
        assert_eq!(clamp_surface_extent(2858, 1489, 2048), (2048, 1489));
        assert_eq!(clamp_surface_extent(0, 0, 2048), (1, 1));
    }

    #[test]
    fn surface_format_prefers_8bit_sdr_over_hdr_float() {
        let hdr_first = [
            wgpu::TextureFormat::Rgba16Float,
            wgpu::TextureFormat::Rgb10a2Unorm,
            wgpu::TextureFormat::Bgra8UnormSrgb,
            wgpu::TextureFormat::Bgra8Unorm,
        ];
        assert_eq!(
            select_surface_format(&hdr_first),
            Some(wgpu::TextureFormat::Bgra8Unorm)
        );
        let srgb_only = [
            wgpu::TextureFormat::Rgba16Float,
            wgpu::TextureFormat::Bgra8UnormSrgb,
        ];
        assert_eq!(
            select_surface_format(&srgb_only),
            Some(wgpu::TextureFormat::Bgra8UnormSrgb)
        );
        assert_eq!(select_surface_format(&[]), None);
    }
}
