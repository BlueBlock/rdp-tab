//! Collapsible Host Sidebar displaying the persistent `hosts.toml` nested folder tree,
//! tags, search filter, Quick Connect bar, and read-only watched `.rdp` folders.

use std::collections::BTreeMap;
use std::path::PathBuf;

use egui::{
    Color32, CornerRadius, Margin, Pos2, Rect, RichText, Sense, Stroke, TextureHandle, Vec2,
};
use rdptab_core::{
    CredentialEntry, FolderNode, HostEntry, HostLibrary, ImportedRdp, TabModel, TabStatus,
    TransportKind,
};
#[cfg(windows)]
use rdptab_platform::{HyperVVmInfo, HyperVVmState};
use rdptab_platform::{native_folder_picker_available, pick_folder};

use crate::hyperv_ui::HyperVDiscoveryState;
#[cfg(windows)]
use crate::hyperv_ui::vm_to_host_entry;
use crate::ui_theme::{UiPalette, primary_button};
use crate::watcher::{RdpWatchSnapshot, WatchedFolderState};

/// Mutable UI state owned by the collapsible host sidebar.
#[derive(Debug, Default)]
pub struct SidebarState {
    /// Quick Connect input (`host[:port]` or `user@host[:port]`).
    pub quick_connect_input: String,
    /// Unified filter across saved hosts, folders, tags, and watched `.rdp` files.
    pub search_input: String,
    /// Optional active tag chip filter.
    pub selected_tag: Option<String>,
    /// Input buffer for adding a new read-only `.rdp` watch directory.
    pub watch_dir_input: String,
    /// Whether the inline "Add watch folder" row is currently expanded.
    pub show_add_watch_input: bool,
    /// Non-fatal `hosts.toml` load/save warning banner shown inside the sidebar.
    pub library_error_banner: Option<String>,
}

/// Request emitted by the sidebar to open the Add Host modal.
#[derive(Debug, Clone)]
pub enum AddHostRequest {
    /// Blank Add Host form.
    Blank,
    /// Pre-filled from Quick Connect or a read-only `.rdp` file.
    Prefilled(Box<HostEntry>),
}

/// Actions emitted by the sidebar during one UI frame.
#[derive(Debug, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct SidebarActions {
    /// Focus an already-open tab for this host, or connect in a new tab if not open.
    pub connect_host: Option<HostEntry>,
    /// Always open a fresh session tab even if a tab for this host is already open.
    pub connect_new_tab_host: Option<HostEntry>,
    /// Open/focus every saved host inside the given normalized folder path.
    pub connect_folder: Option<String>,
    /// Ad-hoc Quick Connect target string to record in MRU history (zero passwords).
    pub quick_connect_target: Option<String>,
    /// Open Add Host modal.
    pub open_add_host: Option<AddHostRequest>,
    /// Open Edit Host modal for a saved host ID.
    pub open_edit_host: Option<String>,
    /// Move saved host `(host_id, target_folder)` cleanly without opening the full modal.
    pub move_host_folder: Option<(String, String)>,
    /// Delete saved host by ID from `hosts.toml`.
    pub delete_host: Option<String>,
    /// Open Add Credential modal for a reusable named credential.
    pub open_add_credential: bool,
    /// Open Edit Credential modal for a saved credential ID.
    pub open_edit_credential: Option<String>,
    /// Add a read-only `.rdp` folder to `hosts.toml::rdp_watch_dirs`.
    pub add_watch_dir: Option<PathBuf>,
    /// Remove a read-only `.rdp` folder from `hosts.toml::rdp_watch_dirs`.
    pub remove_watch_dir: Option<PathBuf>,
    /// Trigger an immediate read-only refresh of watched `.rdp` folders.
    pub refresh_watch_dirs: bool,
    /// Trigger a Hyper-V WMI scan using `hyperv_state.host_input`.
    pub refresh_hyperv_vms: bool,
    /// Open the `Ctrl+K` fuzzy Quick Switcher modal.
    pub open_quick_switcher: bool,
    /// Open the Pinned TLS Certificates manager modal.
    pub open_certs_dialog: bool,
    /// Open the Diagnostics & Connection Inspector modal.
    pub open_diagnostics_dialog: bool,
    /// Current rendered width of the sidebar panel for persisting resized width.
    pub sidebar_width_px: Option<f32>,
}

/// Renders the left collapsible host sidebar.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn render_sidebar(
    root_ui: &mut egui::Ui,
    library: &HostLibrary,
    open_tabs: &[TabModel],
    rdp_snapshot: &RdpWatchSnapshot,
    hyperv_state: &mut HyperVDiscoveryState,
    state: &mut SidebarState,
    initial_width: f32,
    recent_quick_connects: &[String],
    pinned_cert_count: usize,
    owner_hwnd: Option<isize>,
    palette: UiPalette,
    brand_icon: Option<&TextureHandle>,
    actions: &mut SidebarActions,
) {
    let panel_frame = egui::Frame::new()
        .fill(palette.sidebar_bg)
        .stroke(Stroke::new(1.0, palette.border_subtle))
        .inner_margin(Margin::symmetric(10, 10));

    let panel_resp = egui::Panel::left("host_sidebar")
        .default_size(initial_width.clamp(200.0, 440.0))
        .min_size(200.0)
        .max_size(440.0)
        .resizable(true)
        .frame(panel_frame)
        .show(root_ui, |ui| {
            render_header(ui, palette, brand_icon, actions);
            render_error_banner(ui, &mut state.library_error_banner);
            render_quick_connect(
                ui,
                &mut state.quick_connect_input,
                recent_quick_connects,
                palette,
                actions,
            );
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(5.0);
            render_search_and_tags(ui, library, state, palette);
            ui.add_space(5.0);
            ui.separator();
            ui.add_space(4.0);

            let scroll_max_h = (ui.available_height() - 44.0).max(120.0);
            egui::ScrollArea::vertical()
                .id_salt("sidebar_scroll")
                .max_height(scroll_max_h)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    render_saved_hosts_section(ui, library, open_tabs, state, palette, actions);
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);
                    render_credentials_section(ui, library, &state.search_input, palette, actions);
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);
                    render_watched_rdp_collapsible(
                        ui,
                        library,
                        rdp_snapshot,
                        state,
                        owner_hwnd,
                        palette,
                        actions,
                    );
                    #[cfg(windows)]
                    {
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(6.0);
                        render_hyperv_collapsible(
                            ui,
                            hyperv_state,
                            &state.search_input,
                            palette,
                            actions,
                        );
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = hyperv_state;
                    }
                });

            ui.add_space(4.0);
            ui.separator();
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let cert_lbl = if pinned_cert_count > 0 {
                    format!("TLS Certs ({pinned_cert_count})")
                } else {
                    "TLS Certs".to_owned()
                };
                if ui
                    .small_button(
                        RichText::new(cert_lbl)
                            .small()
                            .color(palette.text_secondary),
                    )
                    .on_hover_text("Inspect or revoke pinned TLS certificates (known_certs.toml)")
                    .clicked()
                {
                    actions.open_certs_dialog = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button(
                            RichText::new("Diagnostics")
                                .small()
                                .color(palette.text_secondary),
                        )
                        .on_hover_text("Inspect GPU, H.264, session stats & copy redacted report")
                        .clicked()
                    {
                        actions.open_diagnostics_dialog = true;
                    }
                });
            });
        });

    actions.sidebar_width_px = Some(panel_resp.response.rect.width());
}

fn render_header(
    ui: &mut egui::Ui,
    palette: UiPalette,
    brand_icon: Option<&TextureHandle>,
    actions: &mut SidebarActions,
) {
    ui.horizontal(|ui| {
        if let Some(tex) = brand_icon {
            ui.image((tex.id(), Vec2::splat(22.0)));
        }
        ui.label(
            RichText::new("RDPTab")
                .size(16.0)
                .strong()
                .color(palette.text_primary),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(primary_button("+ Host", palette))
                .on_hover_text("Add a saved host to hosts.toml")
                .clicked()
            {
                actions.open_add_host = Some(AddHostRequest::Blank);
            }
        });
    });
    ui.add_space(6.0);
}

fn render_error_banner(ui: &mut egui::Ui, error_banner: &mut Option<String>) {
    let mut dismiss = false;
    if let Some(err) = error_banner.as_deref() {
        egui::Frame::new()
            .fill(Color32::from_rgb(120, 53, 15))
            .stroke(Stroke::new(1.0, Color32::from_rgb(251, 191, 36)))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::same(6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(err).small().color(Color32::WHITE));
                    if ui.small_button("×").clicked() {
                        dismiss = true;
                    }
                });
            });
        ui.add_space(4.0);
    }
    if dismiss {
        *error_banner = None;
    }
}

fn render_quick_connect(
    ui: &mut egui::Ui,
    quick_connect_input: &mut String,
    recent_quick_connects: &[String],
    palette: UiPalette,
    actions: &mut SidebarActions,
) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("QUICK CONNECT")
                .small()
                .strong()
                .color(palette.text_muted),
        );
        if !recent_quick_connects.is_empty() {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.menu_button(
                    RichText::new("Recent")
                        .small()
                        .color(palette.text_secondary),
                    |ui| {
                        for recent in recent_quick_connects {
                            if ui.button(recent).clicked() {
                                if let Some(entry) = HostEntry::from_quick_connect(recent) {
                                    actions.quick_connect_target = Some(recent.clone());
                                    actions.connect_host = Some(entry);
                                }
                                ui.close();
                            }
                        }
                    },
                );
            });
        }
    });
    let resp = ui.add_sized(
        Vec2::new(ui.available_width(), 26.0),
        egui::TextEdit::singleline(quick_connect_input).hint_text("user@host[:3389]"),
    );
    let enter_pressed = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let parsed = HostEntry::from_quick_connect(quick_connect_input);
        let can_connect = parsed.is_some();
        let connect_clicked = ui
            .add_enabled(can_connect, primary_button("Connect", palette))
            .clicked();
        if (enter_pressed || connect_clicked)
            && let Some(entry) = parsed.clone()
        {
            actions.quick_connect_target = Some(quick_connect_input.trim().to_owned());
            actions.connect_host = Some(entry);
            quick_connect_input.clear();
        }

        if ui
            .add_enabled(can_connect, egui::Button::new("Save…"))
            .on_hover_text("Save this target into hosts.toml")
            .clicked()
            && let Some(entry) = parsed
        {
            actions.open_add_host = Some(AddHostRequest::Prefilled(Box::new(entry)));
        }
    });
}

fn render_search_and_tags(
    ui: &mut egui::Ui,
    library: &HostLibrary,
    state: &mut SidebarState,
    palette: UiPalette,
) {
    ui.horizontal(|ui| {
        let width = if state.search_input.is_empty() {
            ui.available_width()
        } else {
            (ui.available_width() - 26.0).max(80.0)
        };
        ui.add_sized(
            Vec2::new(width, 24.0),
            egui::TextEdit::singleline(&mut state.search_input)
                .hint_text("Filter hosts, creds, #tags, .rdp…"),
        );
        if !state.search_input.is_empty()
            && ui.small_button("×").on_hover_text("Clear filter").clicked()
        {
            state.search_input.clear();
        }
    });

    let all_tags = library.all_tags();
    if !all_tags.is_empty() {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
            for tag in all_tags {
                let active = state
                    .selected_tag
                    .as_deref()
                    .is_some_and(|sel| sel.eq_ignore_ascii_case(&tag));
                let label = format!("#{tag}");
                let btn = egui::Button::new(RichText::new(label).small().color(if active {
                    Color32::WHITE
                } else {
                    palette.accent_glow
                }))
                .fill(if active {
                    palette.accent
                } else {
                    palette.card_bg
                })
                .stroke(Stroke::new(
                    1.0,
                    if active {
                        palette.accent_glow
                    } else {
                        palette.border_subtle
                    },
                ))
                .corner_radius(CornerRadius::same(10));
                if ui.add(btn).clicked() {
                    if active {
                        state.selected_tag = None;
                    } else {
                        state.selected_tag = Some(tag);
                    }
                }
            }
        });
    }
}

fn host_live_status_color(
    host: &HostEntry,
    open_tabs: &[TabModel],
    palette: UiPalette,
) -> (Color32, &'static str) {
    let matching_tab = open_tabs
        .iter()
        .find(|t| t.host.id == host.id || t.host.endpoint().eq_ignore_ascii_case(&host.endpoint()));
    if let Some(tab) = matching_tab {
        return match tab.status {
            TabStatus::Live { .. } => (palette.success, "Active live session"),
            TabStatus::AwaitingCredentials
            | TabStatus::AwaitingTlsTrust
            | TabStatus::Connecting
            | TabStatus::Reconnecting { .. } => (palette.warning, "Connecting…"),
            TabStatus::Failed { .. } => (palette.danger, "Last attempt failed"),
            TabStatus::Disconnected { .. } => (palette.text_muted, "Disconnected tab"),
        };
    }
    match host.transport {
        TransportKind::HyperVVmConnect { .. } => (palette.accent_glow, "Hyper-V VMConnect"),
        TransportKind::Standard => (palette.border_strong, "Saved RDP host"),
    }
}

fn paint_tree_chevron(painter: &egui::Painter, center: Pos2, is_open: bool, color: Color32) {
    let pts = if is_open {
        // Downward-pointing crisp chevron triangle
        vec![
            Pos2::new(center.x - 4.0, center.y - 2.0),
            Pos2::new(center.x + 4.0, center.y - 2.0),
            Pos2::new(center.x, center.y + 3.0),
        ]
    } else {
        // Right-pointing crisp chevron triangle
        vec![
            Pos2::new(center.x - 2.0, center.y - 4.0),
            Pos2::new(center.x + 3.0, center.y),
            Pos2::new(center.x - 2.0, center.y + 4.0),
        ]
    };
    painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
}

fn render_section_tree_toggle(
    ui: &mut egui::Ui,
    is_open: bool,
    title: &str,
    palette: UiPalette,
) -> bool {
    let galley = ui.painter().layout_no_wrap(
        title.to_owned(),
        egui::FontId::proportional(11.5),
        palette.text_secondary,
    );
    let total_w = 16.0 + galley.size().x + 4.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(total_w, 22.0), Sense::click());
    let fg = if resp.hovered() {
        palette.text_primary
    } else {
        palette.text_secondary
    };
    paint_tree_chevron(
        ui.painter(),
        Pos2::new(rect.left() + 6.0, rect.center().y),
        is_open,
        fg,
    );
    ui.painter().text(
        Pos2::new(rect.left() + 16.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::proportional(11.5),
        fg,
    );
    resp.clicked()
}

fn render_saved_hosts_section(
    ui: &mut egui::Ui,
    library: &HostLibrary,
    open_tabs: &[TabModel],
    state: &mut SidebarState,
    palette: UiPalette,
    actions: &mut SidebarActions,
) {
    let header_id = ui.make_persistent_id("sidebar_tree_connections_root");
    let mut cs =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), header_id, true);

    ui.horizontal(|ui| {
        if render_section_tree_toggle(
            ui,
            cs.is_open(),
            &format!("CONNECTIONS ({})", library.hosts.len()),
            palette,
        ) {
            cs.toggle(ui);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button("+")
                .on_hover_text("Add saved host to hosts.toml")
                .clicked()
            {
                actions.open_add_host = Some(AddHostRequest::Blank);
            }
        });
    });

    cs.show_body_unindented(ui, |ui| {
        ui.add_space(2.0);
        if library.hosts.is_empty() {
            ui.label(
                RichText::new("No saved connections yet.")
                    .small()
                    .color(palette.text_muted),
            );
            if ui.small_button("+ Add First Host").clicked() {
                actions.open_add_host = Some(AddHostRequest::Blank);
            }
            return;
        }

        let tree = library.folder_tree(&state.search_input, state.selected_tag.as_deref());
        if tree.is_empty() {
            ui.label(
                RichText::new("No connections match the filter.")
                    .small()
                    .color(palette.text_muted),
            );
            if ui.small_button("Clear Filter").clicked() {
                state.search_input.clear();
                state.selected_tag = None;
            }
            return;
        }

        let force_open = !state.search_input.trim().is_empty() || state.selected_tag.is_some();
        for child in &tree.children {
            render_folder_node(
                ui, library, open_tabs, child, 0, force_open, palette, actions,
            );
        }
        for host in &tree.hosts {
            render_saved_host_row(ui, library, open_tabs, host, 0, palette, actions);
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn render_folder_node(
    ui: &mut egui::Ui,
    library: &HostLibrary,
    open_tabs: &[TabModel],
    node: &FolderNode,
    depth: usize,
    force_open: bool,
    palette: UiPalette,
    actions: &mut SidebarActions,
) {
    let folder_id = ui.make_persistent_id(("host_tree_folder", &node.full_path));
    let mut cs =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), folder_id, true);
    if force_open {
        cs.set_open(true);
    }

    #[allow(clippy::cast_precision_loss)]
    let indent_px = depth as f32 * 14.0;
    let row_h = 25.0;
    let row_w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(row_w, row_h), Sense::click());

    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(5), palette.card_hover_bg);
    }
    paint_tree_guides(ui, rect, depth, palette);

    let chevron_cx = rect.left() + indent_px + 10.0;
    paint_tree_chevron(
        ui.painter(),
        Pos2::new(chevron_cx, rect.center().y),
        cs.is_open(),
        palette.text_secondary,
    );
    ui.painter().text(
        Pos2::new(chevron_cx + 10.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        &node.name,
        egui::FontId::proportional(13.0),
        palette.text_primary,
    );
    ui.painter().text(
        Pos2::new(rect.right() - 8.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        format!("{}", node.total_hosts()),
        egui::FontId::monospace(11.0),
        palette.text_muted,
    );

    if resp.clicked() {
        cs.toggle(ui);
    }
    let total_in_folder = node.total_hosts();
    resp.on_hover_text("Click to expand/collapse · Right-click to connect all")
        .context_menu(|ui| {
            if total_in_folder > 0
                && ui
                    .button(format!("Connect All ({total_in_folder})"))
                    .clicked()
            {
                actions.connect_folder = Some(node.full_path.clone());
                ui.close();
            }
            if ui.button("New Host in Folder…").clicked() {
                let mut prefill = HostEntry::from_quick_connect("server.local")
                    .unwrap_or_else(|| HostEntry::from_quick_connect("localhost").expect("valid"));
                prefill.id.clear();
                prefill.name.clear();
                prefill.address.clear();
                prefill.folder.clone_from(&node.full_path);
                actions.open_add_host = Some(AddHostRequest::Prefilled(Box::new(prefill)));
                ui.close();
            }
        });

    cs.show_body_unindented(ui, |ui| {
        for child in &node.children {
            render_folder_node(
                ui,
                library,
                open_tabs,
                child,
                depth + 1,
                force_open,
                palette,
                actions,
            );
        }
        for host in &node.hosts {
            render_saved_host_row(ui, library, open_tabs, host, depth + 1, palette, actions);
        }
    });
}

fn paint_tree_guides(ui: &egui::Ui, rect: Rect, depth: usize, palette: UiPalette) {
    let painter = ui.painter();
    for lvl in 0..depth {
        #[allow(clippy::cast_precision_loss)]
        let x = rect.left() + (lvl as f32) * 14.0 + 10.0;
        painter.line_segment(
            [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
            Stroke::new(1.0, palette.border_subtle),
        );
    }
}

fn format_host_hover_tooltip(
    host: &HostEntry,
    linked_cred: Option<&CredentialEntry>,
    has_open_tab: bool,
) -> String {
    let mut lines = vec![format!("{}  ({})", host.name, host.endpoint())];
    if let Some(cred) = linked_cred {
        lines.push(format!(
            "Credential: {} ({})",
            cred.name,
            cred.account_display()
        ));
    } else if let Some(u) = &host.username {
        lines.push(format!("Username: {u}"));
    }
    if let Some(gw) = &host.gateway {
        lines.push(format!("RD Gateway: {gw}"));
    }
    if matches!(host.transport, TransportKind::HyperVVmConnect { .. }) {
        lines.push("Transport: Hyper-V VMConnect".to_owned());
    }
    if !host.tags.is_empty() {
        let tag_str = host
            .tags
            .iter()
            .map(|t| format!("#{t}"))
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(format!("Tags: {tag_str}"));
    }
    if has_open_tab {
        lines.push("Click to focus open tab · Right-click for New Tab / options".to_owned());
    } else {
        lines.push("Click to connect · Right-click for options".to_owned());
    }
    lines.join("\n")
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn render_saved_host_row(
    ui: &mut egui::Ui,
    library: &HostLibrary,
    open_tabs: &[TabModel],
    host: &HostEntry,
    depth: usize,
    palette: UiPalette,
    actions: &mut SidebarActions,
) {
    let linked_cred = host
        .credential_id
        .as_deref()
        .and_then(|id| library.credential_by_id(id));
    let (dot_color, _status_label) = host_live_status_color(host, open_tabs, palette);
    let has_open_tab = open_tabs.iter().any(|t| {
        (!host.id.is_empty() && t.host.id == host.id)
            || (t.host.endpoint().eq_ignore_ascii_case(&host.endpoint())
                && t.host.transport == host.transport)
    });
    let tooltip = format_host_hover_tooltip(host, linked_cred, has_open_tab);

    #[allow(clippy::cast_precision_loss)]
    let indent_px = depth as f32 * 14.0;
    let row_h = 26.0;
    let total_w = ui.available_width();
    let edit_w = 34.0;
    let main_w = (total_w - edit_w - 4.0).max(96.0);

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(main_w, row_h), Sense::click());
        if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(5), palette.card_hover_bg);
        }
        paint_tree_guides(ui, rect, depth, palette);

        let dot_cx = rect.left() + indent_px + 12.0;
        ui.painter()
            .circle_filled(Pos2::new(dot_cx, rect.center().y), 3.6, dot_color);

        let text_x = dot_cx + 10.0;
        let clip_rect = Rect::from_min_max(
            Pos2::new(text_x, rect.top()),
            Pos2::new(rect.right() - 4.0, rect.bottom()),
        );
        let text_painter = ui.painter().with_clip_rect(clip_rect);
        let name_galley = text_painter.layout_no_wrap(
            host.name.clone(),
            egui::FontId::proportional(13.0),
            palette.text_primary,
        );
        let name_w = name_galley.size().x;
        text_painter.galley(
            Pos2::new(text_x, rect.center().y - name_galley.size().y * 0.5),
            name_galley,
            palette.text_primary,
        );

        let badge_text = linked_cred.map(|c| c.name.as_str()).or_else(|| {
            if matches!(host.transport, TransportKind::HyperVVmConnect { .. }) {
                Some("HV")
            } else if host.gateway.is_some() {
                Some("GW")
            } else {
                None
            }
        });
        if let Some(badge) = badge_text {
            let badge_x = text_x + name_w + 8.0;
            if badge_x + 28.0 < rect.right() {
                text_painter.text(
                    Pos2::new(rect.right() - 4.0, rect.center().y),
                    egui::Align2::RIGHT_CENTER,
                    badge,
                    egui::FontId::proportional(11.0),
                    palette.accent_glow,
                );
            }
        }

        if resp.clicked() {
            actions.connect_host = Some(host.clone());
        }
        let all_folders = library.all_folders();
        resp.on_hover_text(tooltip).context_menu(|ui| {
            if has_open_tab {
                if ui.button("Focus Open Tab").clicked() {
                    actions.connect_host = Some(host.clone());
                    ui.close();
                }
                if ui.button("Open New Session Tab").clicked() {
                    actions.connect_new_tab_host = Some(host.clone());
                    ui.close();
                }
            } else if ui.button("Connect").clicked() {
                actions.connect_host = Some(host.clone());
                ui.close();
            }
            ui.separator();
            if ui.button("Edit Host…").clicked() {
                actions.open_edit_host = Some(host.id.clone());
                ui.close();
            }
            if ui.button("Duplicate Host…").clicked() {
                let mut dup = host.clone();
                dup.id.clear();
                dup.name = format!("{} (Copy)", host.name);
                actions.open_add_host = Some(AddHostRequest::Prefilled(Box::new(dup)));
                ui.close();
            }
            if !all_folders.is_empty() || !host.folder.is_empty() {
                ui.menu_button("Move to Folder", |ui| {
                    if !host.folder.is_empty() && ui.button("(Top Level)").clicked() {
                        actions.move_host_folder = Some((host.id.clone(), String::new()));
                        ui.close();
                    }
                    for folder in &all_folders {
                        if !folder.eq_ignore_ascii_case(&host.folder) && ui.button(folder).clicked()
                        {
                            actions.move_host_folder = Some((host.id.clone(), folder.clone()));
                            ui.close();
                        }
                    }
                });
            }
            ui.separator();
            if ui
                .button(RichText::new("Delete Host").color(palette.danger))
                .clicked()
            {
                actions.delete_host = Some(host.id.clone());
                ui.close();
            }
        });

        if ui
            .add_sized(
                Vec2::new(edit_w, 22.0),
                egui::Button::new(RichText::new("Edit").small().color(palette.text_muted))
                    .frame(false),
            )
            .on_hover_text("Edit or delete this connection")
            .clicked()
        {
            actions.open_edit_host = Some(host.id.clone());
        }
    });
}

fn render_credentials_section(
    ui: &mut egui::Ui,
    library: &HostLibrary,
    search_input: &str,
    palette: UiPalette,
    actions: &mut SidebarActions,
) {
    let header_id = ui.make_persistent_id("sidebar_tree_credentials_root");
    let mut cs =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), header_id, true);

    ui.horizontal(|ui| {
        if render_section_tree_toggle(
            ui,
            cs.is_open(),
            &format!("CREDENTIALS ({})", library.credentials.len()),
            palette,
        ) {
            cs.toggle(ui);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button("+ Cred")
                .on_hover_text(
                    "Save a reusable credential in OS Credential Manager for any RDP host",
                )
                .clicked()
            {
                actions.open_add_credential = true;
            }
        });
    });

    cs.show_body_unindented(ui, |ui| {
        ui.add_space(2.0);
        if library.credentials.is_empty() {
            ui.label(
                RichText::new("Save reusable accounts here and assign them to any host.")
                    .small()
                    .color(palette.text_muted),
            );
            return;
        }

        let matched = library.search_credentials(search_input);
        if matched.is_empty() {
            ui.label(
                RichText::new("No saved credentials match the filter.")
                    .small()
                    .color(palette.text_muted),
            );
            return;
        }

        for cred in matched {
            render_credential_row(ui, library, cred, palette, actions);
        }
    });
}

fn render_credential_row(
    ui: &mut egui::Ui,
    library: &HostLibrary,
    cred: &CredentialEntry,
    palette: UiPalette,
    actions: &mut SidebarActions,
) {
    let usage_count = library.hosts_using_credential(&cred.id);
    let row_h = 26.0;
    let total_w = ui.available_width();
    let edit_w = 34.0;
    let main_w = (total_w - edit_w - 4.0).max(96.0);
    let tooltip = format!(
        "{}\nAccount: {}\nLinked to {} saved host{}\nClick to edit or rotate password",
        cred.name,
        cred.account_display(),
        usage_count,
        if usage_count == 1 { "" } else { "s" }
    );

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(main_w, row_h), Sense::click());
        if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(5), palette.card_hover_bg);
        }

        let dot_cx = rect.left() + 12.0;
        ui.painter()
            .circle_filled(Pos2::new(dot_cx, rect.center().y), 3.4, palette.accent_glow);

        let text_x = dot_cx + 10.0;
        let clip_rect = Rect::from_min_max(
            Pos2::new(text_x, rect.top()),
            Pos2::new(rect.right() - 4.0, rect.bottom()),
        );
        let text_painter = ui.painter().with_clip_rect(clip_rect);
        let label_galley = text_painter.layout_no_wrap(
            cred.name.clone(),
            egui::FontId::proportional(13.0),
            palette.accent_glow,
        );
        let label_w = label_galley.size().x;
        text_painter.galley(
            Pos2::new(text_x, rect.center().y - label_galley.size().y * 0.5),
            label_galley,
            palette.accent_glow,
        );

        let right_meta = if usage_count > 0 {
            format!("{} ({usage_count})", cred.account_display())
        } else {
            cred.account_display()
        };
        if text_x + label_w + 24.0 < rect.right() {
            text_painter.text(
                Pos2::new(rect.right() - 4.0, rect.center().y),
                egui::Align2::RIGHT_CENTER,
                right_meta,
                egui::FontId::proportional(11.0),
                palette.text_muted,
            );
        }

        if resp.clicked() {
            actions.open_edit_credential = Some(cred.id.clone());
        }
        resp.on_hover_text(tooltip).context_menu(|ui| {
            if ui.button("Edit / Rotate Password…").clicked() {
                actions.open_edit_credential = Some(cred.id.clone());
                ui.close();
            }
        });

        if ui
            .add_sized(
                Vec2::new(edit_w, 22.0),
                egui::Button::new(RichText::new("Edit").small().color(palette.text_muted))
                    .frame(false),
            )
            .on_hover_text("Edit, rotate password, or delete this credential")
            .clicked()
        {
            actions.open_edit_credential = Some(cred.id.clone());
        }
    });
}

fn render_watched_rdp_collapsible(
    ui: &mut egui::Ui,
    library: &HostLibrary,
    rdp_snapshot: &RdpWatchSnapshot,
    state: &mut SidebarState,
    owner_hwnd: Option<isize>,
    palette: UiPalette,
    actions: &mut SidebarActions,
) {
    let header_id = ui.make_persistent_id("sidebar_tree_watched_rdp_root");
    let default_open = !library.rdp_watch_dirs.is_empty();
    let mut cs = egui::collapsing_header::CollapsingState::load_with_default_open(
        ui.ctx(),
        header_id,
        default_open,
    );
    if state.show_add_watch_input
        || (!state.search_input.trim().is_empty() && rdp_snapshot.total_rdp_files() > 0)
    {
        cs.set_open(true);
    }

    ui.horizontal(|ui| {
        if render_section_tree_toggle(
            ui,
            cs.is_open(),
            &format!("WATCHED .RDP ({})", rdp_snapshot.total_rdp_files()),
            palette,
        ) {
            cs.toggle(ui);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button("+ Watch")
                .on_hover_text("Watch a folder read-only for .rdp files")
                .clicked()
            {
                state.show_add_watch_input = !state.show_add_watch_input;
                if state.show_add_watch_input {
                    cs.set_open(true);
                }
            }
            if !library.rdp_watch_dirs.is_empty()
                && ui
                    .small_button("Refresh")
                    .on_hover_text("Rescan watched .rdp folders read-only now")
                    .clicked()
            {
                actions.refresh_watch_dirs = true;
            }
        });
    });

    cs.show_body_unindented(ui, |ui| {
        render_watched_rdp_body(ui, library, rdp_snapshot, state, owner_hwnd, actions);
    });
}

#[cfg(windows)]
fn render_hyperv_collapsible(
    ui: &mut egui::Ui,
    hyperv_state: &mut HyperVDiscoveryState,
    search_input: &str,
    palette: UiPalette,
    actions: &mut SidebarActions,
) {
    let header_id = ui.make_persistent_id("sidebar_tree_hyperv_root");
    let mut cs = egui::collapsing_header::CollapsingState::load_with_default_open(
        ui.ctx(),
        header_id,
        false,
    );
    if !hyperv_state.vms.is_empty() || hyperv_state.loading {
        cs.set_open(true);
    }

    ui.horizontal(|ui| {
        let count_str = if hyperv_state.vms.is_empty() {
            String::new()
        } else {
            format!(" ({})", hyperv_state.vms.len())
        };
        if render_section_tree_toggle(
            ui,
            cs.is_open(),
            &format!("HYPER-V VMS{count_str}"),
            palette,
        ) {
            cs.toggle(ui);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add_enabled(
                    !hyperv_state.loading,
                    egui::Button::new(if hyperv_state.loading {
                        "Scanning…"
                    } else {
                        "Scan"
                    })
                    .small(),
                )
                .on_hover_text("Discover local or remote Hyper-V VMs via native WMI")
                .clicked()
            {
                cs.set_open(true);
                actions.refresh_hyperv_vms = true;
            }
        });
    });

    cs.show_body_unindented(ui, |ui| {
        render_hyperv_section(ui, hyperv_state, search_input, actions);
    });
}

fn render_watched_rdp_body(
    ui: &mut egui::Ui,
    library: &HostLibrary,
    rdp_snapshot: &RdpWatchSnapshot,
    state: &mut SidebarState,
    owner_hwnd: Option<isize>,
    actions: &mut SidebarActions,
) {
    ui.label(
        RichText::new("Read-only import · preserves rdpsign.exe (edit in RdpCraft)")
            .small()
            .weak(),
    );

    if state.show_add_watch_input {
        ui.add_space(4.0);
        let input_resp = ui.add_sized(
            Vec2::new(ui.available_width(), 22.0),
            egui::TextEdit::singleline(&mut state.watch_dir_input)
                .hint_text("Folder containing .rdp files…"),
        );
        let enter_add = input_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            let trimmed = state.watch_dir_input.trim();
            if ui
                .add_enabled(!trimmed.is_empty(), egui::Button::new("Add"))
                .clicked()
                || (enter_add && !trimmed.is_empty())
            {
                actions.add_watch_dir = Some(PathBuf::from(trimmed));
                state.watch_dir_input.clear();
                state.show_add_watch_input = false;
            }
            if native_folder_picker_available()
                && ui.button("Browse…").clicked()
                && let Some(picked) =
                    pick_folder("Select Read-Only .rdp Folder to Watch", owner_hwnd)
            {
                actions.add_watch_dir = Some(picked);
                state.watch_dir_input.clear();
                state.show_add_watch_input = false;
            }
            if ui.button("Cancel").clicked() {
                state.show_add_watch_input = false;
            }
        });
    }

    ui.add_space(4.0);
    if library.rdp_watch_dirs.is_empty() {
        ui.label(
            RichText::new("No watched .rdp folders configured.")
                .small()
                .weak(),
        );
        return;
    }

    let query = state.search_input.trim().to_ascii_lowercase();
    let tag_filter = state.selected_tag.as_deref().map(str::to_ascii_lowercase);

    for watch_dir in &library.rdp_watch_dirs {
        let folder_state = rdp_snapshot.folders.iter().find(|f| f.root == *watch_dir);
        render_watched_folder_group(
            ui,
            watch_dir,
            folder_state,
            &query,
            tag_filter.as_deref(),
            actions,
        );
    }
}

fn render_watched_folder_group(
    ui: &mut egui::Ui,
    watch_dir: &std::path::Path,
    folder_state: Option<&WatchedFolderState>,
    query: &str,
    tag_filter: Option<&str>,
    actions: &mut SidebarActions,
) {
    let dir_label = watch_dir
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map_or_else(|| watch_dir.display().to_string(), ToOwned::to_owned);

    let matching: Vec<&ImportedRdp> = folder_state
        .map(|st| {
            st.imported
                .iter()
                .filter(|rdp| rdp_matches_filter(rdp, query, tag_filter))
                .collect()
        })
        .unwrap_or_default();

    let count_suffix = match folder_state {
        Some(st) if st.root_error.is_some() => "!".to_owned(),
        Some(_) => matching.len().to_string(),
        None => "…".to_owned(),
    };

    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{dir_label} ({count_suffix})"))
                .small()
                .strong(),
        )
        .on_hover_text(watch_dir.display().to_string());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button("×")
                .on_hover_text("Stop watching folder (does not modify or delete any files)")
                .clicked()
            {
                actions.remove_watch_dir = Some(watch_dir.to_path_buf());
            }
        });
    });

    let Some(st) = folder_state else {
        ui.label(RichText::new("Scanning read-only…").small().weak());
        return;
    };

    if let Some(err) = &st.root_error {
        ui.label(
            RichText::new(format!("Unavailable: {err}"))
                .small()
                .color(Color32::from_rgb(251, 191, 36)),
        );
        return;
    }

    if matching.is_empty() {
        let msg = if st.imported.is_empty() {
            "No .rdp files found."
        } else {
            "No .rdp files match filter."
        };
        ui.label(RichText::new(msg).small().weak());
    } else {
        render_rdp_subfolders(ui, watch_dir, &matching, actions);
    }

    render_rdp_file_errors(ui, watch_dir, &st.file_errors);
    ui.add_space(4.0);
}

fn render_rdp_subfolders(
    ui: &mut egui::Ui,
    watch_dir: &std::path::Path,
    matching: &[&ImportedRdp],
    actions: &mut SidebarActions,
) {
    let mut by_subfolder: BTreeMap<&str, Vec<&ImportedRdp>> = BTreeMap::new();
    for &rdp in matching {
        by_subfolder
            .entry(rdp.host.folder.as_str())
            .or_default()
            .push(rdp);
    }
    for (subfolder, items) in by_subfolder {
        if subfolder.is_empty() {
            for rdp in items {
                render_rdp_item_row(ui, rdp, actions);
            }
        } else {
            egui::CollapsingHeader::new(
                RichText::new(format!("{subfolder} ({})", items.len())).small(),
            )
            .id_salt(("rdp_sub", watch_dir, subfolder))
            .default_open(true)
            .show(ui, |ui| {
                for rdp in items {
                    render_rdp_item_row(ui, rdp, actions);
                }
            });
        }
    }
}

fn render_rdp_file_errors(
    ui: &mut egui::Ui,
    watch_dir: &std::path::Path,
    file_errors: &[(PathBuf, String)],
) {
    if file_errors.is_empty() {
        return;
    }
    egui::CollapsingHeader::new(
        RichText::new(format!("{} unreadable .rdp file(s)", file_errors.len()))
            .small()
            .color(Color32::from_rgb(251, 191, 36)),
    )
    .id_salt(("rdp_errs", watch_dir))
    .default_open(false)
    .show(ui, |ui| {
        for (path, err) in file_errors {
            ui.label(
                RichText::new(format!(
                    "{}: {err}",
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("unknown.rdp")
                ))
                .small()
                .weak(),
            );
        }
    });
}

fn render_rdp_item_row(ui: &mut egui::Ui, rdp: &ImportedRdp, actions: &mut SidebarActions) {
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(49, 46, 129, 70))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(6, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let btn_w = (ui.available_width() - 42.0).max(80.0);
                ui.vertical(|ui| {
                    ui.set_width(btn_w);
                    ui.horizontal(|ui| {
                        let resp = ui
                            .add(
                                egui::Button::new(
                                    RichText::new(&rdp.host.name).color(Color32::WHITE),
                                )
                                .frame(false),
                            )
                            .on_hover_text(rdp.source_path.as_ref().map_or_else(
                                || rdp.host.endpoint(),
                                |p| format!("Launch read-only: {}", p.display()),
                            ));
                        if resp.clicked() {
                            actions.connect_host = Some(rdp.host.clone());
                        }
                        if rdp.is_signed {
                            ui.label(
                                RichText::new("Signed")
                                    .small()
                                    .color(Color32::from_rgb(52, 211, 153)),
                            )
                            .on_hover_text("Contains rdpsign.exe signature (never modified)");
                        }
                    });
                    ui.label(RichText::new(rdp.host.endpoint()).small().weak());
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("+Lib")
                        .on_hover_text("Copy into hosts.toml (leaves original .rdp untouched)")
                        .clicked()
                    {
                        actions.open_add_host =
                            Some(AddHostRequest::Prefilled(Box::new(rdp.host.clone())));
                    }
                });
            });
        });
    ui.add_space(3.0);
}

fn rdp_matches_filter(rdp: &ImportedRdp, query: &str, tag_filter: Option<&str>) -> bool {
    if let Some(req) = tag_filter
        && !rdp.host.tags.iter().any(|t| t.eq_ignore_ascii_case(req))
    {
        return false;
    }
    if query.is_empty() {
        return true;
    }
    query.split_whitespace().all(|tok| {
        let eff = tok.strip_prefix('#').unwrap_or(tok);
        rdp.host.name.to_ascii_lowercase().contains(eff)
            || rdp.host.endpoint().to_ascii_lowercase().contains(eff)
            || rdp.host.folder.to_ascii_lowercase().contains(eff)
            || rdp
                .host
                .username
                .as_deref()
                .is_some_and(|u| u.to_ascii_lowercase().contains(eff))
            || rdp
                .source_path
                .as_ref()
                .is_some_and(|p| p.to_string_lossy().to_ascii_lowercase().contains(eff))
            || rdp
                .host
                .tags
                .iter()
                .any(|t| t.to_ascii_lowercase().contains(eff))
    })
}

#[cfg(windows)]
fn render_hyperv_section(
    ui: &mut egui::Ui,
    hyperv: &mut HyperVDiscoveryState,
    search_input: &str,
    actions: &mut SidebarActions,
) {
    let query = search_input.trim().to_ascii_lowercase();
    let matching: Vec<&HyperVVmInfo> = hyperv
        .vms
        .iter()
        .filter(|vm| {
            query.is_empty()
                || vm.name.to_ascii_lowercase().contains(&query)
                || vm.vm_id.to_ascii_lowercase().contains(&query)
                || vm.host.to_ascii_lowercase().contains(&query)
                || vm.state.label().to_ascii_lowercase().contains(&query)
        })
        .collect();

    let header_title = if hyperv.last_queried_host.is_some() {
        format!("Hyper-V VMs ({})", matching.len())
    } else {
        "Hyper-V VMs".to_owned()
    };

    egui::CollapsingHeader::new(RichText::new(header_title).small().strong())
        .id_salt("sidebar_hyperv_vms")
        .default_open(false)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let edit = ui.add_sized(
                    Vec2::new((ui.available_width() - 68.0).max(90.0), 22.0),
                    egui::TextEdit::singleline(&mut hyperv.host_input).hint_text("localhost"),
                );
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui
                    .add_enabled(!hyperv.loading, egui::Button::new("Scan").small())
                    .on_hover_text("Discover Hyper-V VMs via native Windows WMI")
                    .clicked()
                    || (enter && !hyperv.loading)
                {
                    actions.refresh_hyperv_vms = true;
                }
            });
            ui.add_space(4.0);

            if hyperv.loading {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Querying Hyper-V WMI…").small().weak());
                });
                return;
            }

            if let Some(err) = hyperv.error.as_deref() {
                ui.label(
                    RichText::new(err)
                        .small()
                        .color(Color32::from_rgb(251, 191, 36)),
                );
                return;
            }

            if hyperv.last_queried_host.is_none() {
                ui.label(
                    RichText::new(
                        "Click Scan to discover local or remote Hyper-V VMs (port 2179).",
                    )
                    .small()
                    .weak(),
                );
                return;
            }

            if matching.is_empty() {
                let msg = if hyperv.vms.is_empty() {
                    "No Hyper-V VMs found on this host."
                } else {
                    "No discovered VMs match filter."
                };
                ui.label(RichText::new(msg).small().weak());
                return;
            }

            for vm in matching {
                render_hyperv_vm_row(ui, vm, actions);
            }
        });
}

#[cfg(windows)]
fn render_hyperv_vm_row(ui: &mut egui::Ui, vm: &HyperVVmInfo, actions: &mut SidebarActions) {
    let dot_color = match vm.state {
        HyperVVmState::Running => Color32::from_rgb(52, 211, 153),
        HyperVVmState::Starting | HyperVVmState::Stopping | HyperVVmState::Paused => {
            Color32::from_rgb(251, 191, 36)
        }
        HyperVVmState::Off | HyperVVmState::Saved | HyperVVmState::Other(_) => {
            Color32::from_gray(130)
        }
    };

    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(88, 28, 135, 65))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(6, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let btn_w = (ui.available_width() - 44.0).max(80.0);
                ui.vertical(|ui| {
                    ui.set_width(btn_w);
                    ui.horizontal(|ui| {
                        let (dot_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
                        ui.painter()
                            .circle_filled(dot_rect.center(), 3.5, dot_color);
                        let resp = ui
                            .add(
                                egui::Button::new(RichText::new(&vm.name).color(Color32::WHITE))
                                    .frame(false),
                            )
                            .on_hover_text(format!(
                                "Connect via VMConnect ({}:2179)\nGUID: {}",
                                vm.host, vm.vm_id
                            ));
                        if resp.clicked() {
                            actions.connect_host = Some(vm_to_host_entry(vm));
                        }
                        if vm.enhanced_session_supported {
                            ui.label(
                                RichText::new("Enh")
                                    .small()
                                    .color(Color32::from_rgb(196, 181, 253)),
                            )
                            .on_hover_text("Enhanced Session Mode available");
                        }
                    });
                    ui.label(
                        RichText::new(format!("{} · {}", vm.state.label(), vm.host))
                            .small()
                            .weak(),
                    );
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("+Lib")
                        .on_hover_text("Save this Hyper-V VM into hosts.toml")
                        .clicked()
                    {
                        actions.open_add_host =
                            Some(AddHostRequest::Prefilled(Box::new(vm_to_host_entry(vm))));
                    }
                });
            });
        });
    ui.add_space(3.0);
}
