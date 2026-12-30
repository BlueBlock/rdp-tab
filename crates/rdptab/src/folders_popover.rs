//! Floating per-tab `RDPDR` Shared Folders popover (`MS-RDPEFS`).
//!
//! Lets users inspect, live hot-plug, and live unmount individual local folders
//! (`\\tsclient\<share_name>`) for the active tab without ever redirecting all
//! local drives implicitly.

use std::path::PathBuf;

use egui::{Align2, Color32, CornerRadius, Margin, RichText, Stroke, Vec2};
use rdptab_core::TabId;
use rdptab_engine::{SharedFolderEntry, SharedFolderStatus};
use rdptab_platform::{native_folder_picker_available, pick_folder};

/// Mutable UI state for the per-tab Shared Folders popover.
#[derive(Debug, Default)]
pub struct FoldersPopoverState {
    /// Tab whose folder shares are currently open in the popover (`None` = closed).
    pub open_for_tab: Option<TabId>,
    /// Text input buffer for typing a local folder path manually.
    pub path_input: String,
    /// Whether newly hot-plugged folders should be mounted read-only (enforced natively on Windows).
    pub read_only: bool,
    /// Last non-fatal validation or hot-plug error shown inside the popover.
    pub error_banner: Option<String>,
}

impl FoldersPopoverState {
    /// Toggles the popover for `tab_id`, clearing any stale error banner.
    pub fn toggle(&mut self, tab_id: TabId) {
        if self.open_for_tab == Some(tab_id) {
            self.close();
        } else {
            self.open_for_tab = Some(tab_id);
            self.error_banner = None;
        }
    }

    /// Closes the popover cleanly.
    pub fn close(&mut self) {
        self.open_for_tab = None;
        self.error_banner = None;
    }

    /// Closes the popover if it was bound to a tab that was just closed or switched away from.
    pub fn sync_active_tab(&mut self, active: Option<TabId>) {
        if self.open_for_tab.is_some() && self.open_for_tab != active {
            self.close();
        }
    }
}

/// Actions emitted by [`render_folders_popover`] during one UI frame.
#[derive(Debug, Default)]
pub struct FoldersPopoverActions {
    /// Hot-plug a new local folder into `(tab_id, path, read_only)`.
    pub add_folder: Option<(TabId, PathBuf, bool)>,
    /// Unmount an active folder share `(tab_id, device_id)`.
    pub remove_folder: Option<(TabId, u32)>,
}

/// Renders the per-tab Shared Folders floating panel when open for the active tab.
#[allow(clippy::too_many_arguments)]
pub fn render_folders_popover(
    ctx: &egui::Context,
    tab_id: TabId,
    tab_name: &str,
    is_live_session: bool,
    entries: &[SharedFolderEntry],
    owner_hwnd: Option<isize>,
    state: &mut FoldersPopoverState,
    actions: &mut FoldersPopoverActions,
) {
    if state.open_for_tab != Some(tab_id) {
        return;
    }

    let mut keep_open = true;
    egui::Window::new(format!("Shared Folders — {tab_name}"))
        .id(egui::Id::unique("rdptab_shared_folders_popover"))
        .anchor(Align2::RIGHT_TOP, Vec2::new(-16.0, 92.0))
        .collapsible(false)
        .resizable(false)
        .default_width(470.0)
        .min_width(440.0)
        .max_width(520.0)
        .open(&mut keep_open)
        .show(ctx, |ui| {
            ui.label(
                RichText::new(if is_live_session {
                    "Only explicitly added folders appear remotely under \\\\tsclient\\<name>. Local drives are never redirected automatically."
                } else {
                    "Demo preview: live RDP sessions hot-plug folders over MS-RDPEFS (\\\\tsclient\\<name>) without redirecting all drives."
                })
                .small()
                .weak(),
            );
            ui.add_space(6.0);

            if let Some(err) = state.error_banner.as_deref() {
                egui::Frame::new()
                    .fill(Color32::from_rgb(127, 29, 29))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(248, 113, 113)))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(6))
                    .show(ui, |ui| {
                        ui.label(RichText::new(err).small().color(Color32::WHITE));
                    });
                ui.add_space(6.0);
            }

            if entries.is_empty() {
                egui::Frame::new()
                    .fill(Color32::from_rgb(22, 27, 36))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(45, 55, 72)))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("No folders are shared with this tab.")
                                .small()
                                .weak(),
                        );
                    });
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("folders_popover_list")
                    .max_height(210.0)
                    .show(ui, |ui| {
                        for entry in entries {
                            render_folder_row(ui, tab_id, entry, actions);
                            ui.add_space(4.0);
                        }
                    });
            }

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(6.0);

            ui.label(RichText::new("Hot-Plug Local Folder").small().strong());
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let edit = ui.add_sized(
                    Vec2::new(260.0, 24.0),
                    egui::TextEdit::singleline(&mut state.path_input)
                        .hint_text("C:\\Path\\To\\Folder"),
                );
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.button("Share").clicked() || enter) && !state.path_input.trim().is_empty() {
                    let path = PathBuf::from(state.path_input.trim());
                    actions.add_folder = Some((tab_id, path, state.read_only));
                }
                if native_folder_picker_available()
                    && ui
                        .button("Browse…")
                        .on_hover_text("Pick a local folder to share live with this session")
                        .clicked()
                    && let Some(picked) =
                        pick_folder("Select Folder to Hot-Plug into Session", owner_hwnd)
                {
                    actions.add_folder = Some((tab_id, picked, state.read_only));
                }
            });
            ui.add_space(4.0);
            ui.checkbox(
                &mut state.read_only,
                RichText::new("Mount read-only (blocks remote writes/deletes on Windows)").small(),
            );
        });

    if !keep_open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        state.close();
    }
}

fn render_folder_row(
    ui: &mut egui::Ui,
    tab_id: TabId,
    entry: &SharedFolderEntry,
    actions: &mut FoldersPopoverActions,
) {
    let (status_label, status_color, status_hover) = match &entry.status {
        SharedFolderStatus::Mounted => (
            "Mounted",
            Color32::from_rgb(52, 211, 153),
            format!("Live remotely at \\\\tsclient\\{}", entry.share_name),
        ),
        SharedFolderStatus::Pending => (
            "Pending",
            Color32::from_rgb(251, 191, 36),
            "Waiting for server RDPDR device announcement response".to_owned(),
        ),
        SharedFolderStatus::Rejected(code) => (
            "Rejected",
            Color32::from_rgb(248, 113, 113),
            format!("Server rejected folder announcement ({code})"),
        ),
    };

    egui::Frame::new()
        .fill(Color32::from_rgb(24, 30, 42))
        .stroke(Stroke::new(1.0, Color32::from_rgb(51, 65, 85)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("\\\\tsclient\\{}", entry.share_name))
                        .monospace()
                        .strong()
                        .color(Color32::WHITE),
                );
                if entry.read_only {
                    ui.label(
                        RichText::new("RO")
                            .small()
                            .color(Color32::from_rgb(251, 191, 36)),
                    )
                    .on_hover_text("Read-only mount");
                }
                ui.label(RichText::new(status_label).small().color(status_color))
                    .on_hover_text(status_hover);

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("Unplug")
                        .on_hover_text("Immediately unmount this folder from the remote session")
                        .clicked()
                    {
                        actions.remove_folder = Some((tab_id, entry.device_id));
                    }
                });
            });
            ui.label(
                RichText::new(entry.root_path.display().to_string())
                    .small()
                    .weak(),
            );
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popover_toggle_and_tab_switch_sync() {
        let mut st = FoldersPopoverState::default();
        st.toggle(TabId(1));
        assert_eq!(st.open_for_tab, Some(TabId(1)));
        st.error_banner = Some("bad path".to_owned());

        // Switching active tab closes the popover cleanly and clears errors.
        st.sync_active_tab(Some(TabId(2)));
        assert_eq!(st.open_for_tab, None);
        assert!(st.error_banner.is_none());

        st.toggle(TabId(2));
        assert_eq!(st.open_for_tab, Some(TabId(2)));
        st.toggle(TabId(2));
        assert_eq!(st.open_for_tab, None);
    }
}
