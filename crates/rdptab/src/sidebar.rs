//! Collapsible Host Sidebar displaying the persistent `hosts.toml` nested folder tree,
//! tags, search filter, Quick Connect bar, and read-only watched `.rdp` folders.

use std::collections::BTreeMap;
use std::path::PathBuf;

use egui::{Color32, CornerRadius, Margin, RichText, Stroke, Vec2};
use rdptab_core::{FolderNode, HostEntry, HostLibrary, ImportedRdp, TransportKind};
#[cfg(windows)]
use rdptab_platform::{HyperVVmInfo, HyperVVmState};
use rdptab_platform::{native_folder_picker_available, pick_folder};

use crate::hyperv_ui::HyperVDiscoveryState;
#[cfg(windows)]
use crate::hyperv_ui::vm_to_host_entry;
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
pub struct SidebarActions {
    /// Connect to a host (from Quick Connect, saved host, or read-only `.rdp` entry).
    pub connect_host: Option<HostEntry>,
    /// Open Add Host modal.
    pub open_add_host: Option<AddHostRequest>,
    /// Open Edit Host modal for a saved host ID.
    pub open_edit_host: Option<String>,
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
}

/// Renders the left collapsible host sidebar.
#[allow(clippy::too_many_arguments)]
pub fn render_sidebar(
    root_ui: &mut egui::Ui,
    library: &HostLibrary,
    rdp_snapshot: &RdpWatchSnapshot,
    hyperv_state: &mut HyperVDiscoveryState,
    state: &mut SidebarState,
    owner_hwnd: Option<isize>,
    actions: &mut SidebarActions,
) {
    egui::Panel::left("host_sidebar")
        .default_size(276.0)
        .min_size(224.0)
        .max_size(460.0)
        .resizable(true)
        .show(root_ui, |ui| {
            render_header(ui, actions);
            render_error_banner(ui, &mut state.library_error_banner);
            render_quick_connect(ui, &mut state.quick_connect_input, actions);
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(4.0);
            render_search_and_tags(ui, library, state);
            ui.add_space(4.0);
            ui.separator();

            egui::ScrollArea::vertical()
                .id_salt("sidebar_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    render_saved_hosts_section(ui, library, state, actions);
                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(6.0);
                    render_watched_rdp_section(
                        ui,
                        library,
                        rdp_snapshot,
                        state,
                        owner_hwnd,
                        actions,
                    );
                    #[cfg(windows)]
                    {
                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(6.0);
                        render_hyperv_section(ui, hyperv_state, &state.search_input, actions);
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = hyperv_state;
                    }
                });
        });
}

fn render_header(ui: &mut egui::Ui, actions: &mut SidebarActions) {
    ui.horizontal(|ui| {
        ui.heading("RDPTab");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button("+ Host")
                .on_hover_text("Add a saved host to hosts.toml")
                .clicked()
            {
                actions.open_add_host = Some(AddHostRequest::Blank);
            }
            if ui
                .small_button("Ctrl+K")
                .on_hover_text("Open fuzzy Quick Switcher (Ctrl+K)")
                .clicked()
            {
                actions.open_quick_switcher = true;
            }
        });
    });
    ui.add_space(2.0);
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
    actions: &mut SidebarActions,
) {
    ui.label(RichText::new("Quick Connect").small().strong());
    let resp = ui.add_sized(
        Vec2::new(ui.available_width(), 24.0),
        egui::TextEdit::singleline(quick_connect_input).hint_text("user@host[:3389]"),
    );
    let enter_pressed = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let parsed = HostEntry::from_quick_connect(quick_connect_input);
        let can_connect = parsed.is_some();
        let connect_clicked = ui
            .add_enabled(can_connect, egui::Button::new("Connect"))
            .clicked();
        if (enter_pressed || connect_clicked)
            && let Some(entry) = parsed.clone()
        {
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

fn render_search_and_tags(ui: &mut egui::Ui, library: &HostLibrary, state: &mut SidebarState) {
    ui.horizontal(|ui| {
        let width = if state.search_input.is_empty() {
            ui.available_width()
        } else {
            (ui.available_width() - 26.0).max(80.0)
        };
        ui.add_sized(
            Vec2::new(width, 22.0),
            egui::TextEdit::singleline(&mut state.search_input)
                .hint_text("Filter hosts, folders, #tags, .rdp…"),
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
                    Color32::from_rgb(147, 197, 253)
                }))
                .fill(if active {
                    Color32::from_rgb(37, 99, 235)
                } else {
                    Color32::from_rgb(30, 41, 59)
                })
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

fn render_saved_hosts_section(
    ui: &mut egui::Ui,
    library: &HostLibrary,
    state: &mut SidebarState,
    actions: &mut SidebarActions,
) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Saved Hosts ({})", library.hosts.len()))
                .small()
                .strong(),
        );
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
    ui.add_space(2.0);

    if library.hosts.is_empty() {
        ui.label(
            RichText::new("No saved hosts in hosts.toml yet.")
                .small()
                .weak(),
        );
        if ui.small_button("+ Add First Host").clicked() {
            actions.open_add_host = Some(AddHostRequest::Blank);
        }
        return;
    }

    let tree = library.folder_tree(&state.search_input, state.selected_tag.as_deref());
    if tree.is_empty() {
        ui.label(
            RichText::new("No saved hosts match the current filter.")
                .small()
                .weak(),
        );
        if ui.small_button("Clear Filter").clicked() {
            state.search_input.clear();
            state.selected_tag = None;
        }
        return;
    }

    let force_open = !state.search_input.trim().is_empty() || state.selected_tag.is_some();
    for child in &tree.children {
        render_folder_node(ui, child, force_open, actions);
    }
    for host in &tree.hosts {
        render_saved_host_row(ui, host, actions);
    }
}

fn render_folder_node(
    ui: &mut egui::Ui,
    node: &FolderNode,
    force_open: bool,
    actions: &mut SidebarActions,
) {
    let header_text = format!("{} ({})", node.name, node.total_hosts());
    let mut header = egui::CollapsingHeader::new(RichText::new(header_text).strong())
        .id_salt(("host_folder", &node.full_path))
        .default_open(true);
    if force_open {
        header = header.open(Some(true));
    }
    header.show(ui, |ui| {
        for child in &node.children {
            render_folder_node(ui, child, force_open, actions);
        }
        for host in &node.hosts {
            render_saved_host_row(ui, host, actions);
        }
    });
}

fn render_saved_host_row(ui: &mut egui::Ui, host: &HostEntry, actions: &mut SidebarActions) {
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(30, 41, 59, 120))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(6, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let mut detail_parts = vec![host.endpoint()];
                if let Some(u) = &host.username {
                    detail_parts.insert(0, u.clone());
                }
                if host.gateway.is_some() {
                    detail_parts.push("GW".to_owned());
                }
                if matches!(host.transport, TransportKind::HyperVVmConnect { .. }) {
                    detail_parts.push("HV".to_owned());
                }
                if !host.shared_folders.is_empty() {
                    detail_parts.push(format!("{} dir", host.shared_folders.len()));
                }

                let btn_w = (ui.available_width() - 38.0).max(80.0);
                ui.vertical(|ui| {
                    ui.set_width(btn_w);
                    let connect_resp = ui
                        .add(
                            egui::Button::new(
                                RichText::new(&host.name).strong().color(Color32::WHITE),
                            )
                            .frame(false),
                        )
                        .on_hover_text(format!("Connect to {}", host.endpoint()));
                    if connect_resp.clicked() {
                        actions.connect_host = Some(host.clone());
                    }
                    ui.label(RichText::new(detail_parts.join(" · ")).small().weak());
                    if !host.tags.is_empty() {
                        let tag_line = host
                            .tags
                            .iter()
                            .map(|t| format!("#{t}"))
                            .collect::<Vec<_>>()
                            .join(" ");
                        ui.label(
                            RichText::new(tag_line)
                                .small()
                                .color(Color32::from_rgb(125, 211, 252)),
                        );
                    }
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("Edit")
                        .on_hover_text("Edit or delete this saved host")
                        .clicked()
                    {
                        actions.open_edit_host = Some(host.id.clone());
                    }
                });
            });
        });
    ui.add_space(3.0);
}

fn render_watched_rdp_section(
    ui: &mut egui::Ui,
    library: &HostLibrary,
    rdp_snapshot: &RdpWatchSnapshot,
    state: &mut SidebarState,
    owner_hwnd: Option<isize>,
    actions: &mut SidebarActions,
) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Watched .rdp ({})", rdp_snapshot.total_rdp_files()))
                .small()
                .strong(),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button("+ Watch")
                .on_hover_text("Watch a folder read-only for .rdp files")
                .clicked()
            {
                state.show_add_watch_input = !state.show_add_watch_input;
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
