//! `winit` + `egui-wgpu` native GPU desktop application shell for `RDPTab`.
//!
//! Uses Direct3D 12 on Windows, Metal on macOS, and Vulkan on Linux with
//! automatic fallback on GPU-less VMs, uploading dirty-rect `0x00RRGGBB` frames
//! straight into per-tab `Bgra8Unorm` textures.

use std::collections::HashMap;
use std::sync::Arc;

use egui::{Color32, CornerRadius, Margin, RichText, Sense, Stroke, Vec2};
use egui_wgpu::Renderer as EguiWgpuRenderer;
use egui_wgpu::ScreenDescriptor;
use egui_winit::State as EguiWinitState;
use rdptab_core::{
    ChordAction, HostEntry, HostLibrary, KeyChord, Modifiers, TabId, TabStatus, TabWorkspace,
};
use rdptab_engine::{SessionCommand, SessionEvent, spawn_demo_session};
use rdptab_gpu::{DesktopBlitCallback, DesktopGpuResources, preferred_backends};
use rdptab_platform::{SystemTheme, apply_native_window_chrome, detect_system_theme};
use tokio::sync::mpsc;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
use winit::window::{Fullscreen, Window, WindowAttributes, WindowId};

/// Startup options passed from the CLI to the GUI shell.
#[derive(Debug, Clone, Default)]
pub struct GuiLaunchOptions {
    /// Pre-seeded hosts to open on startup.
    pub initial_hosts: Vec<HostEntry>,
    /// Open synthetic Slice 1 GPU dirty-rect demo tabs on startup.
    pub demo_tabs: usize,
}

/// Runs the native GPU `RDPTab` GUI event loop.
pub fn run_gui(options: GuiLaunchOptions) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("rdptab-io")
        .build()
        .map_err(|e| format!("failed to start Tokio runtime: {e}"))?;

    let event_loop = EventLoop::new().map_err(|e| format!("failed to create event loop: {e}"))?;
    event_loop.set_control_flow(ControlFlow::Poll);

    let mut app = RdpTabApp::new(runtime, options);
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

struct RdpTabApp {
    runtime: tokio::runtime::Runtime,
    options: GuiLaunchOptions,
    window: Option<Arc<Window>>,
    gpu: Option<GpuState>,
    egui_ctx: egui::Context,
    egui_winit: Option<EguiWinitState>,
    system_theme: SystemTheme,
    workspace: TabWorkspace,
    library: HostLibrary,
    sidebar_open: bool,
    quick_connect_input: String,
    search_input: String,
    modifiers: ModifiersState,
    event_tx: mpsc::Sender<SessionEvent>,
    event_rx: mpsc::Receiver<SessionEvent>,
    session_cmds: HashMap<TabId, mpsc::Sender<SessionCommand>>,
    demo_counter: u32,
}

impl RdpTabApp {
    fn new(runtime: tokio::runtime::Runtime, options: GuiLaunchOptions) -> Self {
        let (event_tx, event_rx) = mpsc::channel(256);
        let system_theme = detect_system_theme();
        let egui_ctx = egui::Context::default();
        apply_egui_theme(&egui_ctx, system_theme);

        let mut library = HostLibrary::default();
        for h in &options.initial_hosts {
            library.hosts.push(h.clone());
        }

        Self {
            runtime,
            options,
            window: None,
            gpu: None,
            egui_ctx,
            egui_winit: None,
            system_theme,
            workspace: TabWorkspace::new(),
            library,
            sidebar_open: true,
            quick_connect_input: String::new(),
            search_input: String::new(),
            modifiers: ModifiersState::empty(),
            event_tx,
            event_rx,
            session_cmds: HashMap::new(),
            demo_counter: 1,
        }
    }

    fn open_demo_tab(&mut self, name: Option<String>) {
        let n = self.demo_counter;
        self.demo_counter += 1;
        let label = name.unwrap_or_else(|| format!("win-lab-{n:02}.example.invalid"));
        let mut host = HostEntry::from_quick_connect(&label).unwrap_or_else(|| {
            HostEntry::from_quick_connect("win-lab.example.invalid").expect("valid host")
        });
        host.name = format!("Win11-{n:02}");
        self.spawn_tab_with_demo(host, n);
    }

    fn spawn_tab_with_demo(&mut self, host: HostEntry, seed: u32) {
        let tab_id = self.workspace.open_tab(host);
        let (cmd_tx, cmd_rx) = mpsc::channel(32);
        self.session_cmds.insert(tab_id, cmd_tx);
        spawn_demo_session(
            self.runtime.handle(),
            tab_id,
            seed,
            1280,
            720,
            self.event_tx.clone(),
            cmd_rx,
        );
    }

    fn close_tab(&mut self, id: TabId) {
        if let Some(tx) = self.session_cmds.remove(&id) {
            let _ = tx.try_send(SessionCommand::Disconnect);
        }
        self.workspace.close_tab(id);
        if let Some(gpu) = self.gpu.as_mut()
            && let Some(res) = gpu
                .egui_renderer
                .callback_resources
                .get_mut::<DesktopGpuResources>()
        {
            res.remove_tab(id.0);
        }
    }

    fn drain_session_events(&mut self) {
        let mut processed = 0usize;
        while processed < 64 {
            let Ok(ev) = self.event_rx.try_recv() else {
                break;
            };
            processed += 1;
            match ev {
                SessionEvent::Connected {
                    tab_id,
                    width,
                    height,
                } => {
                    if let Some(tab) = self.workspace.tab_mut(tab_id) {
                        tab.status = TabStatus::Live {
                            width,
                            height,
                            rtt_ms: Some(1),
                        };
                    }
                }
                SessionEvent::Frame { tab_id, update } => {
                    if let Some(gpu) = self.gpu.as_mut()
                        && let Some(res) = gpu
                            .egui_renderer
                            .callback_resources
                            .get_mut::<DesktopGpuResources>()
                        && let (Some(rw), Some(rh)) =
                            (update.region.width(), update.region.height())
                    {
                        res.upload_dirty_rect(
                            &gpu.device,
                            &gpu.queue,
                            tab_id.0,
                            u32::from(update.full_width.get()),
                            u32::from(update.full_height.get()),
                            u32::from(update.region.left),
                            u32::from(update.region.top),
                            u32::from(rw),
                            u32::from(rh),
                            &update.pixels,
                        );
                    }
                }
                SessionEvent::Disconnected { tab_id, reason } => {
                    if let Some(tab) = self.workspace.tab_mut(tab_id) {
                        tab.status = TabStatus::Disconnected { reason };
                    }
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
                self.workspace.cycle_tab(-1);
            }
            ChordAction::NextTab => {
                self.workspace.cycle_tab(1);
            }
            ChordAction::SelectTabIndex(idx) => {
                if let Some(tab) = self.workspace.tabs().get(idx) {
                    let id = tab.id;
                    self.workspace.activate(id);
                }
            }
            ChordAction::ToggleTabWall => {
                self.workspace.tab_wall_open = !self.workspace.tab_wall_open;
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
                self.sidebar_open = true;
            }
        }
    }

    fn render_frame(&mut self) {
        self.drain_session_events();

        let (Some(window), Some(gpu), Some(egui_winit)) =
            (self.window.clone(), self.gpu.as_mut(), self.egui_winit.as_mut())
        else {
            return;
        };

        let raw_input = egui_winit.take_egui_input(&window);
        let backend_label = gpu.backend_label.clone();
        let adapter_name = gpu.adapter_name.clone();
        let mut actions = UiFrameActions::default();

        let full_output = self.egui_ctx.run_ui(raw_input, |root_ui| {
            render_tab_strip(
                root_ui,
                &mut self.sidebar_open,
                &mut self.workspace,
                &backend_label,
                &adapter_name,
                &mut actions,
            );
            if self.sidebar_open && !self.workspace.fullscreen {
                render_sidebar(
                    root_ui,
                    &self.library,
                    &mut self.quick_connect_input,
                    &mut self.search_input,
                    &mut actions,
                );
            }
            render_central_area(
                root_ui,
                &self.workspace,
                &backend_label,
                &adapter_name,
                &mut actions,
            );
        });

        let egui::FullOutput {
            platform_output,
            textures_delta,
            shapes,
            pixels_per_point,
            ..
        } = full_output;
        egui_winit.handle_platform_output(&window, platform_output);
        submit_egui_frame(
            &window,
            gpu,
            &self.egui_ctx,
            shapes,
            pixels_per_point,
            &textures_delta,
        );

        if let Some(id) = actions.activate_tab {
            self.workspace.activate(id);
        }
        if let Some(id) = actions.close_tab {
            self.close_tab(id);
        }
        if actions.open_demo {
            self.open_demo_tab(None);
        }
        if let Some(host) = actions.quick_connect_host {
            let seed = self.demo_counter;
            self.demo_counter += 1;
            self.spawn_tab_with_demo(host, seed);
        }
    }
}

#[derive(Default)]
struct UiFrameActions {
    activate_tab: Option<TabId>,
    close_tab: Option<TabId>,
    open_demo: bool,
    quick_connect_host: Option<HostEntry>,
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
            egui::Frame::side_top_panel(root_ui.style())
                .inner_margin(Margin::symmetric(8, 6)),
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
                        TabStatus::Connecting | TabStatus::Reconnecting { .. } => {
                            Color32::from_rgb(251, 191, 36)
                        }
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
                    .on_hover_text("Open a Slice 1 dirty-rect GPU demo tab")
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
                RichText::new("Slice 1 · Native GPU Pipeline")
                    .small()
                    .weak(),
            );
            ui.separator();

            ui.label(RichText::new("Quick Connect").strong());
            let resp = ui.add(
                egui::TextEdit::singleline(quick_connect_input).hint_text("user@host:3389"),
            );
            let submit = (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                || ui.button("Connect").clicked();
            if submit && let Some(entry) = HostEntry::from_quick_connect(quick_connect_input) {
                actions.quick_connect_host = Some(entry);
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
                    RichText::new("No saved hosts yet. Use Quick Connect or click + Demo Tab.")
                        .small()
                        .weak(),
                );
            } else {
                for host in filtered {
                    if ui
                        .button(format!("{}  ({})", host.name, host.endpoint()))
                        .clicked()
                    {
                        actions.quick_connect_host = Some(host);
                    }
                }
            }
        });
}

fn render_central_area(
    root_ui: &mut egui::Ui,
    workspace: &TabWorkspace,
    backend_label: &str,
    adapter_name: &str,
    actions: &mut UiFrameActions,
) {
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
                        ui.label("Zero-swizzle Bgra8Unorm dirty-rect renderer ready.");
                        ui.add_space(10.0);
                        if ui.button("Launch Live GPU Demo Tab").clicked() {
                            actions.open_demo = true;
                        }
                    });
                });
                return;
            }

            if workspace.tab_wall_open {
                render_tab_wall(ui, workspace, &mut actions.activate_tab);
            } else if let Some(active_id) = workspace.active_tab_id() {
                let avail = ui.available_rect_before_wrap();
                ui.painter().add(egui_wgpu::Callback::new_paint_callback(
                    avail,
                    DesktopBlitCallback { tab_id: active_id.0 },
                ));
            }
        });
}

fn submit_egui_frame(
    window: &Window,
    gpu: &mut GpuState,
    egui_ctx: &egui::Context,
    shapes: Vec<egui::epaint::ClippedShape>,
    pixels_per_point: f32,
    textures_delta: &egui::TexturesDelta,
) {
    let paint_jobs = egui_ctx.tessellate(shapes, pixels_per_point);
    let screen_descriptor = ScreenDescriptor {
        size_in_pixels: [gpu.surface_config.width, gpu.surface_config.height],
        pixels_per_point,
    };

    for (id, deltas) in &textures_delta.set {
        for delta in deltas {
            gpu.egui_renderer
                .update_texture(&gpu.device, &gpu.queue, *id, delta);
        }
    }

    let surface_texture = match gpu.surface.get_current_texture() {
        wgpu::CurrentSurfaceTexture::Success(tex)
        | wgpu::CurrentSurfaceTexture::Suboptimal(tex) => tex,
        wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
            let sz = window.inner_size();
            gpu.resize(sz.width, sz.height);
            return;
        }
        wgpu::CurrentSurfaceTexture::Timeout
        | wgpu::CurrentSurfaceTexture::Occluded
        | wgpu::CurrentSurfaceTexture::Validation => return,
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

    for id in &textures_delta.free {
        gpu.egui_renderer.free_texture(id);
    }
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
                            let (rect, resp) = ui.allocate_exact_size(
                                Vec2::new(tile_w, tile_h),
                                Sense::click(),
                            );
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

fn apply_egui_theme(ctx: &egui::Context, theme: SystemTheme) {
    match theme {
        SystemTheme::Dark => ctx.set_visuals(egui::Visuals::dark()),
        SystemTheme::Light => ctx.set_visuals(egui::Visuals::light()),
    }
}

fn map_physical_key(key: PhysicalKey) -> Option<KeyChord> {
    match key {
        PhysicalKey::Code(KeyCode::Home) => Some(KeyChord::Home),
        PhysicalKey::Code(KeyCode::ArrowLeft) => Some(KeyChord::ArrowLeft),
        PhysicalKey::Code(KeyCode::ArrowRight) => Some(KeyChord::ArrowRight),
        PhysicalKey::Code(KeyCode::Tab) => Some(KeyChord::Tab),
        PhysicalKey::Code(KeyCode::F11) => Some(KeyChord::F11),
        PhysicalKey::Code(KeyCode::Enter) => Some(KeyChord::Enter),
        PhysicalKey::Code(KeyCode::KeyG) => Some(KeyChord::KeyG),
        PhysicalKey::Code(KeyCode::KeyK) => Some(KeyChord::KeyK),
        PhysicalKey::Code(KeyCode::Digit1) => Some(KeyChord::Digit(1)),
        PhysicalKey::Code(KeyCode::Digit2) => Some(KeyChord::Digit(2)),
        PhysicalKey::Code(KeyCode::Digit3) => Some(KeyChord::Digit(3)),
        PhysicalKey::Code(KeyCode::Digit4) => Some(KeyChord::Digit(4)),
        PhysicalKey::Code(KeyCode::Digit5) => Some(KeyChord::Digit(5)),
        PhysicalKey::Code(KeyCode::Digit6) => Some(KeyChord::Digit(6)),
        PhysicalKey::Code(KeyCode::Digit7) => Some(KeyChord::Digit(7)),
        PhysicalKey::Code(KeyCode::Digit8) => Some(KeyChord::Digit(8)),
        PhysicalKey::Code(KeyCode::Digit9) => Some(KeyChord::Digit(9)),
        _ => None,
    }
}

impl ApplicationHandler for RdpTabApp {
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
        for (i, host) in initial_hosts.into_iter().enumerate() {
            self.spawn_tab_with_demo(host, u32::try_from(i + 1).unwrap_or(1));
        }
        for _ in 0..self.options.demo_tabs {
            self.open_demo_tab(None);
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        if let WindowEvent::ModifiersChanged(mods) = &event {
            self.modifiers = mods.state();
        }

        if let WindowEvent::KeyboardInput {
            event:
                KeyEvent {
                    physical_key,
                    state: ElementState::Pressed,
                    repeat: false,
                    ..
                },
            ..
        } = &event
        {
            let mods = Modifiers {
                ctrl: self.modifiers.control_key(),
                alt: self.modifiers.alt_key(),
                shift: self.modifiers.shift_key(),
            };
            if let Some(chord_key) = map_physical_key(*physical_key)
                && let Some(action) = self.workspace.resolve_local_chord(mods, chord_key)
            {
                self.handle_chord(action);
                return;
            }
        }

        if let (Some(egui_winit), Some(window)) = (self.egui_winit.as_mut(), self.window.as_ref())
        {
            let resp = egui_winit.on_window_event(window, &event);
            if resp.consumed {
                return;
            }
        }

        match event {
            WindowEvent::CloseRequested => {
                event_loop.exit();
            }
            WindowEvent::Resized(new_size) => {
                if let Some(gpu) = self.gpu.as_mut() {
                    gpu.resize(new_size.width, new_size.height);
                }
            }
            WindowEvent::RedrawRequested => {
                self.render_frame();
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }
}
