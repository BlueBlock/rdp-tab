//! Polished live GPU **Tab Wall** overview grid.
//!
//! Samples every open tab's existing `Bgra8Unorm` GPU texture directly via
//! [`DesktopBlitCallback`] with zero texture copies, preserving each remote
//! desktop's exact aspect ratio (never stretching mixed or non-16:9 RDP windows),
//! with Obsidian/Slate theming, status badges, Reconnect / Close actions, and
//! keyboard + mouse navigation.

use egui::{Color32, CornerRadius, FontId, Margin, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use rdptab_core::{TabId, TabModel, TabStatus, TransportKind};
use rdptab_gpu::DesktopBlitCallback;

use crate::ui_theme::{UiPalette, tab_close_button};

/// Metadata required to render one Tab Wall preview card.
#[derive(Debug, Clone)]
pub struct TabWallTileMeta {
    /// Tab state model.
    pub tab: TabModel,
    /// Current remote framebuffer dimensions `(width, height)` in pixels.
    pub remote_size: (u16, u16),
    /// Whether this tab already has a GPU framebuffer texture allocated.
    pub has_gpu_frame: bool,
    /// Whether this tab is backed by a real live `IronRDP` session (vs synthetic demo).
    pub is_live_session: bool,
    /// Whether this tab is currently the workspace's active tab.
    pub is_active: bool,
    /// Number of explicitly shared local folders mounted in this tab.
    pub shared_folder_count: usize,
    /// Optional status detail note.
    pub status_note: Option<String>,
}

/// Direction for keyboard grid navigation inside the Tab Wall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabWallNavDir {
    Left,
    Right,
    Up,
    Down,
}

/// Keyboard navigation & layout state for the Tab Wall grid.
#[derive(Debug, Clone)]
pub struct TabWallState {
    /// 0-based index of the currently highlighted tile for keyboard selection.
    pub selected_index: usize,
    /// Column count from the latest layout pass (used for Up/Down navigation).
    pub last_cols: usize,
}

impl Default for TabWallState {
    fn default() -> Self {
        Self {
            selected_index: 0,
            last_cols: 2,
        }
    }
}

impl TabWallState {
    /// Synchronizes keyboard selection with `active_idx` when opening Tab Wall.
    pub fn sync_to_active(&mut self, active_idx: Option<usize>, total: usize) {
        if total == 0 {
            self.selected_index = 0;
        } else {
            self.selected_index = active_idx.unwrap_or(0).min(total - 1);
        }
    }

    /// Clamps selection when tabs are added or closed.
    pub fn clamp(&mut self, total: usize) {
        if total == 0 {
            self.selected_index = 0;
        } else if self.selected_index >= total {
            self.selected_index = total - 1;
        }
    }

    /// Moves the keyboard selection smoothly across the responsive tile grid.
    pub fn navigate(&mut self, dir: TabWallNavDir, total: usize) {
        if total == 0 {
            self.selected_index = 0;
            return;
        }
        self.clamp(total);
        let cols = self.last_cols.max(1);
        match dir {
            TabWallNavDir::Left => {
                self.selected_index = if self.selected_index == 0 {
                    total - 1
                } else {
                    self.selected_index - 1
                };
            }
            TabWallNavDir::Right => {
                self.selected_index = (self.selected_index + 1) % total;
            }
            TabWallNavDir::Up => {
                if self.selected_index >= cols {
                    self.selected_index -= cols;
                }
            }
            TabWallNavDir::Down => {
                let next = self.selected_index + cols;
                if next < total {
                    self.selected_index = next;
                } else {
                    self.selected_index = total - 1;
                }
            }
        }
    }
}

/// Actions emitted by the Tab Wall during one UI frame.
#[derive(Debug, Clone, Copy, Default)]
pub struct TabWallActions {
    /// Activate this tab and exit Tab Wall.
    pub activate_tab: Option<TabId>,
    /// Close this tab.
    pub close_tab: Option<TabId>,
    /// Reconnect this tab (`(tab_id, force_prompt)`).
    pub reconnect_tab: Option<(TabId, bool)>,
    /// Open a synthetic offline GPU demo tab.
    pub open_demo: bool,
    /// Open the `Ctrl+K` Quick Switcher.
    pub open_quick_switcher: bool,
    /// Close Tab Wall and return to the active tab.
    pub exit_wall: bool,
}

/// Computes an aspect-ratio-preserving destination rectangle centered inside `container`
/// for a remote framebuffer of `(remote_w, remote_h)` pixels.
#[must_use]
pub fn fit_aspect_rect(container: Rect, remote_size: (u16, u16)) -> Rect {
    let rw = f32::from(remote_size.0);
    let rh = f32::from(remote_size.1);
    let cw = container.width();
    let ch = container.height();
    if rw <= 0.0 || rh <= 0.0 || cw <= 0.0 || ch <= 0.0 {
        return container;
    }
    let scale = (cw / rw).min(ch / rh);
    let draw_w = (rw * scale).max(1.0).min(cw);
    let draw_h = (rh * scale).max(1.0).min(ch);
    let left = container.left() + (cw - draw_w) * 0.5;
    let top = container.top() + (ch - draw_h) * 0.5;
    Rect::from_min_size(Pos2::new(left, top), Vec2::new(draw_w, draw_h))
}

/// Chooses the grid tile aspect ratio (`width / height`) that best matches the
/// current open RDP sessions (median aspect ratio of live frames, falling back
/// to the active RDP viewport aspect ratio, clamped to a balanced range).
#[must_use]
pub fn preferred_grid_aspect(tiles: &[TabWallTileMeta], viewport_aspect: Option<f32>) -> f32 {
    let mut aspects: Vec<f32> = tiles
        .iter()
        .filter_map(|t| {
            let (w, h) = match t.tab.status {
                TabStatus::Live { width, height, .. } if width > 0 && height > 0 => (width, height),
                _ if t.remote_size.0 > 0 && t.remote_size.1 > 0 => t.remote_size,
                _ => return None,
            };
            Some(f32::from(w) / f32::from(h))
        })
        .collect();

    let raw = if aspects.is_empty() {
        viewport_aspect.unwrap_or(16.0 / 9.0)
    } else {
        aspects.sort_by(f32::total_cmp);
        aspects[aspects.len() / 2]
    };

    raw.clamp(0.85, 2.6)
}

/// Renders the responsive live GPU Tab Wall grid and processes keyboard navigation.
#[allow(clippy::too_many_arguments)]
pub fn render_tab_wall(
    ui: &mut egui::Ui,
    tiles: &[TabWallTileMeta],
    wall_state: &mut TabWallState,
    allow_keyboard_nav: bool,
    viewport_aspect: Option<f32>,
    palette: UiPalette,
    actions: &mut TabWallActions,
) {
    wall_state.clamp(tiles.len());

    if allow_keyboard_nav && !tiles.is_empty() && !ui.ctx().egui_wants_keyboard_input() {
        handle_tab_wall_keyboard(ui, tiles, wall_state, actions);
    }

    render_tab_wall_header(ui, tiles.len(), palette, actions);

    let avail = ui.available_size();
    let pad = 14.0;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let raw_cols = ((avail.x / 360.0).floor() as usize).clamp(1, 4);
    let cols = raw_cols.min(tiles.len().max(1));
    wall_state.last_cols = cols;

    let cols_f32 = f32::from(u16::try_from(cols).unwrap_or(1));
    let card_inner_pad = 16.0;
    let tile_w = ((avail.x - pad * (cols_f32 + 1.0)) / cols_f32 - card_inner_pad).max(220.0);
    let grid_aspect = preferred_grid_aspect(tiles, viewport_aspect);
    let max_tile_h = (avail.y - 120.0).clamp(180.0, 420.0);
    let tile_h = (tile_w / grid_aspect).clamp(140.0, max_tile_h);

    egui::ScrollArea::vertical()
        .id_salt("tab_wall_scroll")
        .show(ui, |ui| {
            ui.add_space(pad);
            egui::Frame::new()
                .inner_margin(Margin::symmetric(14, 0))
                .show(ui, |ui| {
                    egui::Grid::new("tab_wall_grid")
                        .spacing(Vec2::splat(pad))
                        .show(ui, |ui| {
                            for (idx, tile) in tiles.iter().enumerate() {
                                let is_selected = idx == wall_state.selected_index;
                                let hovered = render_tab_wall_card(
                                    ui,
                                    tile,
                                    tile_w,
                                    tile_h,
                                    is_selected,
                                    palette,
                                    actions,
                                );
                                if hovered {
                                    wall_state.selected_index = idx;
                                }
                                if (idx + 1) % cols == 0 {
                                    ui.end_row();
                                }
                            }
                        });
                });
            ui.add_space(pad);
        });
}

fn handle_tab_wall_keyboard(
    ui: &egui::Ui,
    tiles: &[TabWallTileMeta],
    wall_state: &mut TabWallState,
    actions: &mut TabWallActions,
) {
    if ui.ctx().current_pass_index() > 0 {
        return;
    }
    let (left, right, up, down, enter, esc) = ui.input(|i| {
        (
            i.key_pressed(egui::Key::ArrowLeft),
            i.key_pressed(egui::Key::ArrowRight),
            i.key_pressed(egui::Key::ArrowUp),
            i.key_pressed(egui::Key::ArrowDown),
            i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space),
            i.key_pressed(egui::Key::Escape),
        )
    });
    if esc {
        actions.exit_wall = true;
    } else if left {
        wall_state.navigate(TabWallNavDir::Left, tiles.len());
    } else if right {
        wall_state.navigate(TabWallNavDir::Right, tiles.len());
    } else if up {
        wall_state.navigate(TabWallNavDir::Up, tiles.len());
    } else if down {
        wall_state.navigate(TabWallNavDir::Down, tiles.len());
    } else if enter && let Some(tile) = tiles.get(wall_state.selected_index) {
        actions.activate_tab = Some(tile.tab.id);
    }
}

fn render_tab_wall_header(
    ui: &mut egui::Ui,
    count: usize,
    palette: UiPalette,
    actions: &mut TabWallActions,
) {
    egui::Frame::new()
        .fill(palette.chrome_bg)
        .stroke(Stroke::new(1.0, palette.border_subtle))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Tab Wall")
                        .size(17.0)
                        .strong()
                        .color(palette.text_primary),
                );
                egui::Frame::new()
                    .fill(palette.accent_soft_bg)
                    .stroke(Stroke::new(1.0, palette.border_subtle))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(8, 2))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!("{count} open"))
                                .small()
                                .strong()
                                .color(palette.accent_glow),
                        );
                    });
                ui.separator();
                ui.label(
                    RichText::new(
                        "True RDP aspect ratio · Arrow keys + Enter to focus · Esc to exit",
                    )
                    .small()
                    .color(palette.text_muted),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Exit Tab Wall").clicked() {
                        actions.exit_wall = true;
                    }
                    if ui.button("+ Demo Tab").clicked() {
                        actions.open_demo = true;
                    }
                    if ui.button("Ctrl+K").clicked() {
                        actions.open_quick_switcher = true;
                    }
                });
            });
        });
}

#[allow(clippy::too_many_lines)]
fn render_tab_wall_card(
    ui: &mut egui::Ui,
    tile: &TabWallTileMeta,
    tile_w: f32,
    tile_h: f32,
    is_selected: bool,
    palette: UiPalette,
    actions: &mut TabWallActions,
) -> bool {
    let border_stroke = if is_selected {
        Stroke::new(2.0, palette.accent_glow)
    } else if tile.is_active {
        Stroke::new(1.5, palette.success)
    } else {
        Stroke::new(1.0, palette.border_subtle)
    };

    let card_fill = if is_selected {
        palette.card_hover_bg
    } else {
        palette.card_bg
    };

    let card = egui::Frame::new()
        .fill(card_fill)
        .stroke(border_stroke)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(tile_w);
            ui.vertical(|ui| {
                // Live GPU thumbnail framed cleanly at its exact RDP desktop aspect ratio.
                let (rect, preview_resp) =
                    ui.allocate_exact_size(Vec2::new(tile_w, tile_h), Sense::click());
                let matte_bg = if palette.is_dark {
                    Color32::from_rgb(7, 10, 16)
                } else {
                    Color32::from_rgb(226, 232, 240)
                };
                ui.painter()
                    .rect_filled(rect, CornerRadius::same(6), matte_bg);

                if tile.has_gpu_frame {
                    let frame_size = match tile.tab.status {
                        TabStatus::Live { width, height, .. } if width > 0 && height > 0 => {
                            (width, height)
                        }
                        _ => tile.remote_size,
                    };
                    let blit_rect = fit_aspect_rect(rect, frame_size);
                    ui.painter().add(egui_wgpu::Callback::new_paint_callback(
                        blit_rect,
                        DesktopBlitCallback::full(tile.tab.id.0, false),
                    ));
                    ui.painter().rect_stroke(
                        blit_rect,
                        CornerRadius::ZERO,
                        Stroke::new(1.0, palette.border_subtle),
                        egui::StrokeKind::Inside,
                    );
                } else {
                    paint_non_live_placeholder(ui.painter(), rect, tile, palette);
                }
                paint_preview_overlay_badges(ui.painter(), rect, tile);

                if preview_resp.clicked() {
                    actions.activate_tab = Some(tile.tab.id);
                }

                ui.add_space(6.0);
                // Card footer with status dot, host info, and Reconnect / Close actions
                ui.horizontal(|ui| {
                    let (dot_color, _) = status_badge_style(&tile.tab.status);
                    let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(9.0), Sense::hover());
                    ui.painter()
                        .circle_filled(dot_rect.center(), 4.5, dot_color);

                    let name_resp = ui
                        .add(
                            egui::Label::new(
                                RichText::new(&tile.tab.host.name)
                                    .strong()
                                    .color(palette.text_primary),
                            )
                            .sense(Sense::click()),
                        )
                        .on_hover_text(tile.tab.host.endpoint());
                    if name_resp.clicked() {
                        actions.activate_tab = Some(tile.tab.id);
                    }

                    ui.label(
                        RichText::new(tile.tab.host.endpoint())
                            .small()
                            .color(palette.text_muted),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if tab_close_button(ui, false, palette)
                            .on_hover_text("Close tab")
                            .clicked()
                        {
                            actions.close_tab = Some(tile.tab.id);
                        }
                        let can_reconnect = tile.is_live_session
                            || matches!(
                                tile.tab.status,
                                TabStatus::Disconnected { .. } | TabStatus::Failed { .. }
                            );
                        if can_reconnect
                            && ui
                                .small_button("Reconnect")
                                .on_hover_text("Reconnect this session")
                                .clicked()
                        {
                            actions.reconnect_tab = Some((tile.tab.id, false));
                        }
                    });
                });
            });
        });

    card.response.hovered()
}

fn paint_non_live_placeholder(
    painter: &egui::Painter,
    rect: Rect,
    tile: &TabWallTileMeta,
    palette: UiPalette,
) {
    let bg = if palette.is_dark {
        Color32::from_rgb(13, 17, 23)
    } else {
        Color32::from_rgb(241, 245, 249)
    };
    painter.rect_filled(rect, CornerRadius::same(6), bg);
    let (accent, label) = match &tile.tab.status {
        TabStatus::AwaitingCredentials => (palette.warning, "Awaiting Sign-In"),
        TabStatus::AwaitingTlsTrust => (palette.warning, "Verify TLS Certificate"),
        TabStatus::Connecting => (
            palette.accent_glow,
            tile.status_note.as_deref().unwrap_or("Connecting…"),
        ),
        TabStatus::Reconnecting { .. } => (palette.warning, "Reconnecting…"),
        TabStatus::Disconnected { reason } => (palette.text_muted, reason.as_str()),
        TabStatus::Failed { error } => (palette.danger, error.as_str()),
        TabStatus::Live { .. } => (palette.accent_glow, "Awaiting first frame…"),
    };
    let clipped = painter.with_clip_rect(rect.shrink(10.0));
    let wrap_w = (rect.width() - 28.0).max(80.0);
    let galley = clipped.layout(label.to_owned(), FontId::proportional(13.0), accent, wrap_w);
    let text_pos = Pos2::new(
        rect.center().x - galley.size().x * 0.5,
        rect.center().y - galley.size().y * 0.5,
    );
    clipped.galley(text_pos, galley, accent);
}

fn paint_preview_overlay_badges(painter: &egui::Painter, rect: Rect, tile: &TabWallTileMeta) {
    let (dot_color, status_text) = status_badge_style(&tile.tab.status);
    let badge_pos = Pos2::new(rect.left() + 8.0, rect.top() + 8.0);
    let galley = painter.layout_no_wrap(status_text, FontId::proportional(11.0), Color32::WHITE);
    let badge_rect = Rect::from_min_size(
        badge_pos,
        Vec2::new(galley.size().x + 22.0, galley.size().y + 6.0),
    );
    painter.rect_filled(
        badge_rect,
        CornerRadius::same(6),
        Color32::from_rgba_unmultiplied(15, 23, 42, 215),
    );
    painter.circle_filled(
        Pos2::new(badge_rect.left() + 8.0, badge_rect.center().y),
        3.5,
        dot_color,
    );
    painter.galley(
        Pos2::new(badge_rect.left() + 15.0, badge_rect.top() + 3.0),
        galley,
        Color32::WHITE,
    );

    // Optional right-side transport/demo pill
    let mut right_tags: Vec<String> = Vec::new();
    if tile.is_active {
        right_tags.push("Active".to_owned());
    }
    if tile.tab.via_gateway {
        right_tags.push("GW".to_owned());
    }
    if matches!(
        tile.tab.host.transport,
        TransportKind::HyperVVmConnect { .. }
    ) {
        right_tags.push("HV".to_owned());
    }
    if tile.shared_folder_count > 0 {
        right_tags.push(format!("F:{}", tile.shared_folder_count));
    }
    if !tile.is_live_session && matches!(tile.tab.status, TabStatus::Live { .. }) {
        right_tags.push("Demo".to_owned());
    }
    if !right_tags.is_empty() {
        let tag_text = right_tags.join(" · ");
        let tag_galley = painter.layout_no_wrap(
            tag_text,
            FontId::proportional(11.0),
            Color32::from_rgb(191, 219, 254),
        );
        let tag_w = tag_galley.size().x + 12.0;
        let tag_h = tag_galley.size().y + 6.0;
        let tag_rect = Rect::from_min_size(
            Pos2::new(rect.right() - tag_w - 8.0, rect.top() + 8.0),
            Vec2::new(tag_w, tag_h),
        );
        painter.rect_filled(
            tag_rect,
            CornerRadius::same(6),
            Color32::from_rgba_unmultiplied(15, 23, 42, 215),
        );
        painter.galley(
            Pos2::new(tag_rect.left() + 6.0, tag_rect.top() + 3.0),
            tag_galley,
            Color32::from_rgb(191, 219, 254),
        );
    }
}

fn status_badge_style(status: &TabStatus) -> (Color32, String) {
    match status {
        TabStatus::Live {
            width,
            height,
            rtt_ms,
        } => {
            let label = match rtt_ms {
                Some(ms) => format!("Live · {width}×{height} · {ms} ms"),
                None => format!("Live · {width}×{height}"),
            };
            (Color32::from_rgb(52, 211, 153), label)
        }
        TabStatus::Connecting => (Color32::from_rgb(251, 191, 36), "Connecting".to_owned()),
        TabStatus::AwaitingCredentials => (Color32::from_rgb(251, 191, 36), "Sign-in".to_owned()),
        TabStatus::AwaitingTlsTrust => (Color32::from_rgb(251, 191, 36), "Verify TLS".to_owned()),
        TabStatus::Reconnecting { attempt } => (
            Color32::from_rgb(251, 191, 36),
            format!("Reconnecting #{attempt}"),
        ),
        TabStatus::Disconnected { .. } => (Color32::from_gray(145), "Disconnected".to_owned()),
        TabStatus::Failed { .. } => (Color32::from_rgb(248, 113, 113), "Failed".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_aspect_rect_preserves_ultrawide_and_four_by_three_ratios() {
        let container = Rect::from_min_size(Pos2::new(0.0, 0.0), Vec2::new(320.0, 180.0));

        // 4:3 inside 16:9 -> pillarboxed horizontally, full height 180 -> width 240 centered at x=40.
        let r_4_3 = fit_aspect_rect(container, (1024, 768));
        assert!((r_4_3.width() - 240.0).abs() < 0.5);
        assert!((r_4_3.height() - 180.0).abs() < 0.5);
        assert!((r_4_3.left() - 40.0).abs() < 0.5);

        // 21:9 (2520x1080) inside 16:9 -> letterboxed vertically, full width 320.
        let r_uw = fit_aspect_rect(container, (2520, 1080));
        assert!((r_uw.width() - 320.0).abs() < 0.5);
        assert!(r_uw.height() < 145.0);
        assert!(r_uw.top() > 15.0);
    }

    #[test]
    fn grid_navigation_wraps_horizontally_and_moves_vertically() {
        let mut st = TabWallState {
            selected_index: 0,
            last_cols: 3,
        };
        st.navigate(TabWallNavDir::Left, 5);
        assert_eq!(st.selected_index, 4);

        st.navigate(TabWallNavDir::Right, 5);
        assert_eq!(st.selected_index, 0);

        st.navigate(TabWallNavDir::Down, 5);
        assert_eq!(st.selected_index, 3);

        st.navigate(TabWallNavDir::Up, 5);
        assert_eq!(st.selected_index, 0);

        st.navigate(TabWallNavDir::Right, 5);
        st.navigate(TabWallNavDir::Right, 5); // idx 2
        st.navigate(TabWallNavDir::Down, 5); // 2 + 3 = 5 -> clamped to 4
        assert_eq!(st.selected_index, 4);
    }
}
