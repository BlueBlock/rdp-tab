//! `Ctrl+K` fuzzy Quick Switcher command palette modal searching across open tabs,
//! saved `hosts.toml` entries, discovered read-only `.rdp` files, and Quick Connect.

use egui::text::LayoutJob;
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Margin, RichText, Sense, Stroke, TextFormat, Vec2,
};
use rdptab_core::{
    HostEntry, SwitcherCandidate, SwitcherItemKind, SwitcherMatch, TabId, rank_switcher_candidates,
};

/// Action returned when the user selects an item or dismisses the Quick Switcher.
#[derive(Debug, Clone)]
pub enum QuickSwitcherAction {
    /// Switch focus to an already-open tab.
    ActivateTab(TabId),
    /// Open and connect a new tab for the chosen host / `.rdp` / quick-connect target.
    ConnectHost(Box<HostEntry>),
    /// Dismiss the Quick Switcher without changing tabs.
    Close,
}

/// Interactive state for the `Ctrl+K` fuzzy Quick Switcher modal.
#[derive(Debug, Default)]
pub struct QuickSwitcherState {
    query: String,
    last_query: String,
    selected: usize,
    focus_requested: bool,
    opened_this_frame: bool,
}

impl QuickSwitcherState {
    /// Opens a fresh Quick Switcher modal ready for typing.
    pub fn open() -> Self {
        Self {
            query: String::new(),
            last_query: String::new(),
            selected: 0,
            focus_requested: false,
            opened_this_frame: true,
        }
    }

    /// Renders the command palette modal and returns an action when the user selects or closes it.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        candidates: &[SwitcherCandidate],
    ) -> Option<QuickSwitcherAction> {
        let mut action = None;
        let matches = rank_switcher_candidates(&self.query, candidates.to_vec());

        if self.query != self.last_query {
            self.selected = 0;
            self.last_query.clone_from(&self.query);
        }
        if matches.is_empty() {
            self.selected = 0;
        } else {
            self.selected = self.selected.min(matches.len() - 1);
        }

        let (key_action, moved_by_keyboard) = self.handle_keyboard(ctx, &matches);
        if let Some(act) = key_action {
            return Some(act);
        }

        let desired_list_h =
            (f32::from(u16::try_from(matches.len()).unwrap_or(8)) * 46.0).clamp(72.0, 360.0);

        egui::Window::new("Quick Switcher")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 68.0))
            .default_width(580.0)
            .min_width(580.0)
            .max_width(580.0)
            .frame(
                egui::Frame::window(&ctx.global_style())
                    .fill(Color32::from_rgb(20, 24, 32))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(59, 130, 246)))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(12)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let edit = ui.add_sized(
                        Vec2::new(ui.available_width() - 56.0, 28.0),
                        egui::TextEdit::singleline(&mut self.query)
                            .hint_text(
                                "Jump to open tab, saved host, .rdp file, or type user@host:port…",
                            )
                            .lock_focus(true),
                    );
                    if !self.focus_requested {
                        edit.request_focus();
                        self.focus_requested = true;
                    }
                    if ui.button("Esc").on_hover_text("Close (Esc)").clicked() {
                        action = Some(QuickSwitcherAction::Close);
                    }
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("{} matches", matches.len()))
                            .small()
                            .weak(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new("Up/Down select · Enter open · Esc close")
                                .small()
                                .weak(),
                        );
                    });
                });
                ui.separator();

                if matches.is_empty() {
                    ui.add_space(16.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("No matching tabs, saved hosts, or .rdp files.").weak(),
                        );
                    });
                    ui.add_space(16.0);
                    return;
                }

                egui::ScrollArea::vertical()
                    .min_scrolled_height(desired_list_h)
                    .max_height(360.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (idx, item) in matches.iter().enumerate() {
                            let is_selected = idx == self.selected;
                            let resp = render_switcher_row(ui, idx, item, is_selected);
                            if moved_by_keyboard && is_selected {
                                resp.scroll_to_me(Some(Align::Center));
                            }
                            if resp.hovered() && !moved_by_keyboard {
                                self.selected = idx;
                            }
                            if resp.clicked() {
                                action = Some(action_for_match(item));
                            }
                        }
                    });
            });

        action
    }

    fn handle_keyboard(
        &mut self,
        ctx: &egui::Context,
        matches: &[SwitcherMatch],
    ) -> (Option<QuickSwitcherAction>, bool) {
        if self.opened_this_frame {
            self.opened_this_frame = false;
            return (None, false);
        }
        if ctx.current_pass_index() > 0 {
            return (None, false);
        }

        let (esc, toggle_k, down, up, enter) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Escape),
                i.modifiers.ctrl && i.key_pressed(egui::Key::K),
                i.key_pressed(egui::Key::ArrowDown)
                    || (i.modifiers.ctrl && i.key_pressed(egui::Key::N)),
                i.key_pressed(egui::Key::ArrowUp)
                    || (i.modifiers.ctrl && i.key_pressed(egui::Key::P)),
                i.key_pressed(egui::Key::Enter),
            )
        });

        if esc || toggle_k {
            return (Some(QuickSwitcherAction::Close), false);
        }
        if matches.is_empty() {
            return (None, false);
        }
        if down {
            self.selected = (self.selected + 1) % matches.len();
            return (None, true);
        }
        if up {
            self.selected = if self.selected == 0 {
                matches.len() - 1
            } else {
                self.selected - 1
            };
            return (None, true);
        }
        if enter && let Some(chosen) = matches.get(self.selected) {
            return (Some(action_for_match(chosen)), false);
        }
        (None, false)
    }
}

fn action_for_match(item: &SwitcherMatch) -> QuickSwitcherAction {
    match &item.candidate.kind {
        SwitcherItemKind::OpenTab { tab_id, .. } => QuickSwitcherAction::ActivateTab(*tab_id),
        SwitcherItemKind::SavedHost { .. }
        | SwitcherItemKind::ImportedRdp { .. }
        | SwitcherItemKind::QuickConnect => item
            .candidate
            .host
            .clone()
            .map_or(QuickSwitcherAction::Close, |h| {
                QuickSwitcherAction::ConnectHost(Box::new(h))
            }),
    }
}

fn render_switcher_row(
    ui: &mut egui::Ui,
    row_idx: usize,
    item: &SwitcherMatch,
    is_selected: bool,
) -> egui::Response {
    let fill = if is_selected {
        Color32::from_rgb(30, 58, 138)
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if is_selected {
        Stroke::new(1.0, Color32::from_rgb(96, 165, 250))
    } else {
        Stroke::NONE
    };

    let frame_resp = egui::Frame::new()
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                render_kind_badge(ui, &item.candidate.kind);
                ui.vertical(|ui| {
                    let job = build_highlighted_title(
                        &item.candidate.title,
                        &item.title_match_indices,
                        is_selected,
                    );
                    ui.label(job);
                    if !item.candidate.subtitle.is_empty() {
                        ui.label(RichText::new(&item.candidate.subtitle).small().color(
                            if is_selected {
                                Color32::from_rgb(203, 213, 225)
                            } else {
                                Color32::from_gray(150)
                            },
                        ));
                    }
                });

                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| match &item
                    .candidate
                    .kind
                {
                    SwitcherItemKind::OpenTab {
                        status_label,
                        is_live,
                        is_active,
                        ..
                    } => {
                        let color = if *is_live {
                            Color32::from_rgb(52, 211, 153)
                        } else {
                            Color32::from_rgb(251, 191, 36)
                        };
                        let suffix = if *is_active { " · Active" } else { "" };
                        ui.label(
                            RichText::new(format!("{status_label}{suffix}"))
                                .small()
                                .color(color),
                        );
                    }
                    SwitcherItemKind::ImportedRdp {
                        is_signed: true, ..
                    } => {
                        ui.label(
                            RichText::new("Signed")
                                .small()
                                .color(Color32::from_rgb(52, 211, 153)),
                        );
                    }
                    _ => {}
                });
            });
        });

    ui.interact(
        frame_resp.response.rect,
        ui.make_persistent_id(("switcher_row", row_idx)),
        Sense::click(),
    )
}

fn render_kind_badge(ui: &mut egui::Ui, kind: &SwitcherItemKind) {
    let (label, bg) = match kind {
        SwitcherItemKind::OpenTab { .. } => ("TAB", Color32::from_rgb(37, 99, 235)),
        SwitcherItemKind::SavedHost { .. } => ("HOST", Color32::from_rgb(15, 118, 110)),
        SwitcherItemKind::ImportedRdp { .. } => (".RDP", Color32::from_rgb(109, 40, 217)),
        SwitcherItemKind::QuickConnect => ("GO", Color32::from_rgb(180, 83, 9)),
    };
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(
                RichText::new(label)
                    .monospace()
                    .small()
                    .color(Color32::WHITE)
                    .strong(),
            );
        });
}

fn build_highlighted_title(title: &str, matched: &[usize], is_selected: bool) -> LayoutJob {
    let mut job = LayoutJob::default();
    let normal_color = if is_selected {
        Color32::WHITE
    } else {
        Color32::from_rgb(236, 240, 245)
    };
    let highlight_color = Color32::from_rgb(253, 224, 71);
    let font = FontId::proportional(14.0);

    for (idx, ch) in title.chars().enumerate() {
        let is_match = matched.binary_search(&idx).is_ok();
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        job.append(
            s,
            0.0,
            TextFormat {
                font_id: font.clone(),
                color: if is_match {
                    highlight_color
                } else {
                    normal_color
                },
                ..Default::default()
            },
        );
    }
    job
}
