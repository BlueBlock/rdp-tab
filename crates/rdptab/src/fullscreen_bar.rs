//! Per-tab borderless fullscreen minimal auto-hiding top-edge mini-bar.
//!
//! Reveals smoothly when the pointer enters the top edge (or briefly on entering
//! fullscreen), can be pinned open, and stays out of the way of remote desktop
//! pointer forwarding when hidden.

use std::time::{Duration, Instant};

use egui::{
    Align2, Color32, CornerRadius, Margin, Order, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};
use rdptab_core::{TabId, TabModel, TabStatus};

/// Top-edge logical pixel height that triggers revealing the mini-bar.
pub const REVEAL_TRIGGER_HEIGHT: f32 = 8.0;
/// Logical pixel height that keeps the mini-bar open while hovered.
pub const STAY_OPEN_HEIGHT: f32 = 56.0;
/// Auto-hide grace period after the pointer leaves the mini-bar.
pub const AUTO_HIDE_DELAY: Duration = Duration::from_millis(900);
/// Brief initial visibility duration when entering fullscreen so controls are discoverable.
pub const INITIAL_REVEAL_DURATION: Duration = Duration::from_millis(2400);

/// Pure state machine driving reveal, pin, and auto-hide timing for the fullscreen mini-bar.
#[derive(Debug, Default)]
pub struct FullscreenMiniBarState {
    /// User-pinned state (keeps mini-bar visible continuously in fullscreen).
    pub pinned: bool,
    /// Whether the mini-bar is currently expanded and interactive.
    pub visible: bool,
    /// Scheduled auto-hide instant when the pointer has left an unpinned mini-bar.
    pub hide_at: Option<Instant>,
    /// Last rendered logical `egui::Rect` of the visible mini-bar (for input exclusion).
    pub bar_rect: Option<Rect>,
}

impl FullscreenMiniBarState {
    /// Reveals the mini-bar briefly upon entering per-tab borderless fullscreen.
    pub fn on_enter_fullscreen(&mut self, now: Instant) {
        self.visible = true;
        self.hide_at = if self.pinned {
            None
        } else {
            Some(now + INITIAL_REVEAL_DURATION)
        };
    }

    /// Resets transient visibility state upon leaving fullscreen.
    pub fn on_exit_fullscreen(&mut self) {
        self.visible = false;
        self.hide_at = None;
        self.bar_rect = None;
    }

    /// Toggles pin lock on the mini-bar.
    pub fn toggle_pin(&mut self, now: Instant) {
        self.pinned = !self.pinned;
        if self.pinned {
            self.visible = true;
            self.hide_at = None;
        } else {
            self.hide_at = Some(now + AUTO_HIDE_DELAY);
        }
    }

    /// Updates reveal/auto-hide timers from the latest logical window pointer position.
    ///
    /// Returns `true` when visibility transitioned and an immediate redraw should be scheduled.
    pub fn on_pointer_move(&mut self, logical_x: f32, logical_y: f32, now: Instant) -> bool {
        let in_trigger_edge = logical_y <= REVEAL_TRIGGER_HEIGHT;
        let in_bar_zone = self.visible
            && (self
                .bar_rect
                .is_some_and(|r| r.expand(8.0).contains(Pos2::new(logical_x, logical_y)))
                || logical_y <= STAY_OPEN_HEIGHT);

        if in_trigger_edge || in_bar_zone {
            let changed = !self.visible;
            self.visible = true;
            self.hide_at = None;
            return changed;
        }

        if self.visible && !self.pinned && self.hide_at.is_none() {
            self.hide_at = Some(now + AUTO_HIDE_DELAY);
        }
        false
    }

    /// Evaluates auto-hide expiration at `now`.
    ///
    /// Returns the next deadline to wake the event loop if an auto-hide timer is pending.
    pub fn tick(&mut self, now: Instant) -> Option<Instant> {
        if !self.visible || self.pinned {
            return None;
        }
        if let Some(deadline) = self.hide_at {
            if now >= deadline {
                self.visible = false;
                self.hide_at = None;
                self.bar_rect = None;
                return None;
            }
            return Some(deadline);
        }
        None
    }

    /// Returns `true` if `(logical_x, logical_y)` falls on the visible mini-bar
    /// (preventing clicks/hovers on the mini-bar from forwarding to the remote session).
    pub fn contains_pointer(&self, logical_x: f32, logical_y: f32) -> bool {
        self.visible
            && self
                .bar_rect
                .is_some_and(|r| r.contains(Pos2::new(logical_x, logical_y)))
    }
}

/// Actions emitted by the fullscreen mini-bar during one UI frame.
#[derive(Debug, Clone, Copy, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct FullscreenBarActions {
    /// Switch to a specific tab.
    pub activate_tab: Option<TabId>,
    /// Cycle to previous (`-1`) or next (`1`) tab.
    pub cycle_tab: Option<isize>,
    /// Toggle Tab Wall overview.
    pub toggle_tab_wall: bool,
    /// Open `Ctrl+K` Quick Switcher.
    pub open_quick_switcher: bool,
    /// Send `Ctrl+Alt+Del` to the active live remote session.
    pub send_ctrl_alt_del: Option<TabId>,
    /// Toggle keyboard grab.
    pub toggle_keyboard_grab: bool,
    /// Toggle mute on the active tab.
    pub toggle_active_mute: bool,
    /// Toggle clipboard sync on the active tab.
    pub toggle_active_clipboard: bool,
    /// Exit borderless fullscreen.
    pub exit_fullscreen: bool,
    /// Toggle mini-bar pin state.
    pub toggle_pin: bool,
}

/// Renders either the expanded auto-hiding top-edge mini-bar or a subtle top grab handle pill.
#[allow(clippy::too_many_arguments)]
pub fn render_fullscreen_mini_bar(
    ctx: &egui::Context,
    state: &mut FullscreenMiniBarState,
    tabs: &[TabModel],
    active_tab_id: Option<TabId>,
    active_is_live_session: bool,
    keyboard_grabbed: bool,
    actions: &mut FullscreenBarActions,
) {
    if !state.visible {
        state.bar_rect = None;
        // Subtle top-center visual cue indicating where hovering reveals the mini-bar.
        let screen = ctx.content_rect();
        let pill = Rect::from_center_size(
            Pos2::new(screen.center().x, screen.top() + 3.0),
            Vec2::new(96.0, 4.0),
        );
        ctx.layer_painter(egui::LayerId::new(
            Order::Foreground,
            egui::Id::unique("fullscreen_bar_peek_pill"),
        ))
        .rect_filled(
            pill,
            CornerRadius::same(2),
            Color32::from_rgba_unmultiplied(148, 163, 184, 115),
        );
        return;
    }

    let area_resp = egui::Area::new(egui::Id::unique("fullscreen_top_mini_bar"))
        .order(Order::Foreground)
        .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 6.0))
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(15, 23, 42, 238))
                .stroke(Stroke::new(1.0, Color32::from_rgb(59, 130, 246)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(10, 5))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let pin_label = if state.pinned { "Pinned" } else { "Pin" };
                        if ui
                            .selectable_label(state.pinned, RichText::new(pin_label).small())
                            .on_hover_text("Pin mini-bar open in fullscreen")
                            .clicked()
                        {
                            actions.toggle_pin = true;
                        }
                        ui.separator();

                        render_fullscreen_tab_pills(ui, tabs, active_tab_id, actions);

                        if ui
                            .small_button("Wall")
                            .on_hover_text("Open live Tab Wall (Ctrl+Alt+G)")
                            .clicked()
                        {
                            actions.toggle_tab_wall = true;
                        }
                        if ui
                            .small_button("Ctrl+K")
                            .on_hover_text("Quick Switcher (Ctrl+Alt+K)")
                            .clicked()
                        {
                            actions.open_quick_switcher = true;
                        }

                        ui.separator();

                        if active_is_live_session
                            && let Some(id) = active_tab_id
                            && ui
                                .small_button("Ctrl+Alt+Del")
                                .on_hover_text("Send Ctrl+Alt+Del to active remote host")
                                .clicked()
                        {
                            actions.send_ctrl_alt_del = Some(id);
                        }

                        render_fullscreen_audio_toggle(ui, tabs, active_tab_id, actions);
                        render_fullscreen_clipboard_toggle(ui, tabs, active_tab_id, actions);

                        let grab_text = if keyboard_grabbed {
                            RichText::new("Ungrab Keys")
                                .small()
                                .color(Color32::from_rgb(251, 191, 36))
                        } else {
                            RichText::new("Grab Keys").small()
                        };
                        if ui
                            .selectable_label(keyboard_grabbed, grab_text)
                            .on_hover_text("Toggle keyboard grab (Ctrl+Alt+Home)")
                            .clicked()
                        {
                            actions.toggle_keyboard_grab = true;
                        }

                        if ui
                            .small_button(
                                RichText::new("Exit Fullscreen")
                                    .small()
                                    .color(Color32::from_rgb(252, 165, 165)),
                            )
                            .on_hover_text("Leave borderless fullscreen (F11 / Ctrl+Alt+Enter)")
                            .clicked()
                        {
                            actions.exit_fullscreen = true;
                        }
                    });
                });
        });

    state.bar_rect = Some(area_resp.response.rect);
}

fn render_fullscreen_audio_toggle(
    ui: &mut egui::Ui,
    tabs: &[TabModel],
    active_tab_id: Option<TabId>,
    actions: &mut FullscreenBarActions,
) {
    let Some(active_tab) = active_tab_id.and_then(|id| tabs.iter().find(|t| t.id == id)) else {
        return;
    };
    if !active_tab.host.audio {
        return;
    }
    let mute_text = if active_tab.muted {
        RichText::new("Muted")
            .small()
            .color(Color32::from_rgb(252, 165, 165))
    } else {
        RichText::new("Audio").small()
    };
    if ui
        .selectable_label(active_tab.muted, mute_text)
        .on_hover_text("Toggle per-tab audio mute")
        .clicked()
    {
        actions.toggle_active_mute = true;
    }
}

fn render_fullscreen_clipboard_toggle(
    ui: &mut egui::Ui,
    tabs: &[TabModel],
    active_tab_id: Option<TabId>,
    actions: &mut FullscreenBarActions,
) {
    let Some(active_tab) = active_tab_id.and_then(|id| tabs.iter().find(|t| t.id == id)) else {
        return;
    };
    if !active_tab.host.clipboard {
        return;
    }
    let disabled = !active_tab.clipboard_enabled;
    let clip_text = if disabled {
        RichText::new("Clip Off")
            .small()
            .color(Color32::from_rgb(252, 165, 165))
    } else {
        RichText::new(format!(
            "Clip {}",
            active_tab.clipboard_direction.short_label()
        ))
        .small()
    };
    if ui
        .selectable_label(disabled, clip_text)
        .on_hover_text("Toggle per-tab clipboard synchronization")
        .clicked()
    {
        actions.toggle_active_clipboard = true;
    }
}

fn render_fullscreen_tab_pills(
    ui: &mut egui::Ui,
    tabs: &[TabModel],
    active_tab_id: Option<TabId>,
    actions: &mut FullscreenBarActions,
) {
    if tabs.len() > 1
        && ui
            .small_button("<")
            .on_hover_text("Previous tab (Ctrl+Alt+Left)")
            .clicked()
    {
        actions.cycle_tab = Some(-1);
    }

    // Render compact tab pills (bounded so very large workspaces stay crisp).
    let active_pos = active_tab_id
        .and_then(|id| tabs.iter().position(|t| t.id == id))
        .unwrap_or(0);
    let max_pills = 5usize;
    let start = active_pos.saturating_sub(max_pills / 2);
    let end = (start + max_pills).min(tabs.len());
    let start = end.saturating_sub(max_pills);

    for tab in &tabs[start..end] {
        let is_active = active_tab_id == Some(tab.id);
        let dot_color = match tab.status {
            TabStatus::Live { .. } => Color32::from_rgb(52, 211, 153),
            TabStatus::Failed { .. } => Color32::from_rgb(248, 113, 113),
            TabStatus::Disconnected { .. } => Color32::from_gray(140),
            _ => Color32::from_rgb(251, 191, 36),
        };
        egui::Frame::new()
            .fill(if is_active {
                Color32::from_rgb(37, 99, 235)
            } else {
                Color32::from_rgb(30, 41, 59)
            })
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(6, 2))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(6.0), Sense::hover());
                    ui.painter().circle_filled(r.center(), 3.0, dot_color);
                    if ui
                        .add(
                            egui::Label::new(
                                RichText::new(&tab.host.name).small().color(Color32::WHITE),
                            )
                            .sense(Sense::click()),
                        )
                        .clicked()
                    {
                        actions.activate_tab = Some(tab.id);
                    }
                });
            });
    }

    if tabs.len() > 1
        && ui
            .small_button(">")
            .on_hover_text("Next tab (Ctrl+Alt+Right)")
            .clicked()
    {
        actions.cycle_tab = Some(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mini_bar_reveals_at_top_edge_auto_hides_and_respects_pin() {
        let t0 = Instant::now();
        let mut bar = FullscreenMiniBarState::default();
        bar.on_enter_fullscreen(t0);
        assert!(bar.visible);
        assert!(bar.tick(t0 + Duration::from_millis(500)).is_some());

        // Auto-hides after initial reveal duration.
        assert!(
            bar.tick(t0 + INITIAL_REVEAL_DURATION + Duration::from_millis(1))
                .is_none()
        );
        assert!(!bar.visible);

        // Moving pointer into top edge reveals immediately.
        let t1 = t0 + Duration::from_secs(5);
        assert!(bar.on_pointer_move(640.0, 2.0, t1));
        assert!(bar.visible);
        assert!(bar.hide_at.is_none());

        // Moving pointer away schedules auto-hide after AUTO_HIDE_DELAY.
        let t2 = t1 + Duration::from_millis(100);
        assert!(!bar.on_pointer_move(640.0, 400.0, t2));
        assert!(bar.visible);
        assert!(bar.tick(t2 + Duration::from_millis(200)).is_some());
        assert!(
            bar.tick(t2 + AUTO_HIDE_DELAY + Duration::from_millis(1))
                .is_none()
        );
        assert!(!bar.visible);

        // Pinning keeps bar visible indefinitely.
        let t3 = t2 + Duration::from_secs(2);
        bar.toggle_pin(t3);
        assert!(bar.pinned);
        assert!(bar.visible);
        bar.on_pointer_move(640.0, 600.0, t3 + Duration::from_millis(10));
        assert!(bar.tick(t3 + Duration::from_secs(60)).is_none());
        assert!(bar.visible);
    }
}
