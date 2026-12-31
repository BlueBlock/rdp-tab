//! Pinned TLS Certificates Manager modal (`known_certs.toml`).
//!
//! Lets the user inspect, search, copy SHA-256 fingerprints, and revoke/unpin
//! saved Trust-On-First-Use (TOFU) server certificates without editing TOML by hand.

use egui::{CornerRadius, Margin, RichText, Stroke, Vec2};
use rdptab_core::{CertPin, TrustStore, format_fingerprint_colons};

use crate::ui_theme::UiPalette;

/// Actions emitted by the Pinned Certificates modal during one frame.
#[derive(Debug, Default)]
pub struct CertsDialogActions {
    /// Remove a single pinned certificate by canonical `host:port` key.
    pub revoke_endpoint: Option<String>,
    /// Remove every pinned certificate after confirmation.
    pub revoke_all: bool,
}

/// Interactive state for the Pinned TLS Certificates manager.
#[derive(Debug, Default)]
pub struct CertsDialogState {
    /// Whether the modal is open.
    pub open: bool,
    /// Case-insensitive search query over endpoint, subject, and fingerprint.
    pub filter: String,
    /// Pending confirmation flag for "Revoke All".
    pub confirm_clear_all: bool,
    /// Last user-visible feedback notice (for example after revoking or copying).
    pub notice: Option<String>,
}

impl CertsDialogState {
    /// Opens the modal and resets transient confirmation state.
    pub fn open(&mut self) {
        self.open = true;
        self.confirm_clear_all = false;
        self.notice = None;
    }

    /// Renders the Pinned TLS Certificates modal when open.
    #[allow(clippy::too_many_lines)]
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        store: &TrustStore,
        store_path_display: Option<&str>,
        palette: UiPalette,
    ) -> CertsDialogActions {
        let mut actions = CertsDialogActions::default();
        if !self.open {
            return actions;
        }

        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.open = false;
            self.confirm_clear_all = false;
            return actions;
        }

        let mut keep_open = self.open;
        let mut close_clicked = false;
        egui::Window::new("Pinned TLS Certificates")
            .open(&mut keep_open)
            .collapsible(false)
            .resizable(true)
            .default_width(640.0)
            .min_width(480.0)
            .max_height(560.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(
                        "Certificates trusted via TOFU pinning. Revoke a pin if a server's certificate was rotated or rebuilt.",
                    )
                    .small()
                    .color(palette.text_secondary),
                );
                if let Some(path) = store_path_display {
                    ui.label(RichText::new(path).monospace().small().color(palette.text_muted));
                }
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.filter)
                            .desired_width(260.0)
                            .hint_text("Filter by host, CN, or fingerprint…"),
                    );
                    if !self.filter.is_empty() && ui.small_button("Clear").clicked() {
                        self.filter.clear();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{} pinned", store.pins.len()))
                                .small()
                                .color(palette.text_muted),
                        );
                    });
                });

                if let Some(note) = &self.notice {
                    ui.add_space(4.0);
                    ui.label(RichText::new(note).small().color(palette.success));
                }

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                let needle = self.filter.trim().to_ascii_lowercase();
                let matching: Vec<(&String, &CertPin)> = store
                    .pins
                    .iter()
                    .filter(|(endpoint, pin)| {
                        if needle.is_empty() {
                            return true;
                        }
                        endpoint.to_ascii_lowercase().contains(&needle)
                            || pin
                                .subject
                                .as_deref()
                                .unwrap_or_default()
                                .to_ascii_lowercase()
                                .contains(&needle)
                            || pin.sha256.to_ascii_lowercase().contains(&needle)
                    })
                    .collect();

                if matching.is_empty() {
                    egui::Frame::new()
                        .fill(palette.chrome_bg)
                        .stroke(Stroke::new(1.0, palette.border_subtle))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(16))
                        .show(ui, |ui| {
                            let msg = if store.pins.is_empty() {
                                "No pinned TLS certificates stored yet. Trust & Pin a host's certificate when connecting."
                            } else {
                                "No pinned certificates match your search filter."
                            };
                            ui.label(RichText::new(msg).small().color(palette.text_muted));
                        });
                } else {
                    egui::ScrollArea::vertical()
                        .id_salt("pinned_certs_scroll")
                        .max_height(320.0)
                        .show(ui, |ui| {
                            for (endpoint, pin) in matching {
                                let formatted = format_fingerprint_colons(&pin.sha256);
                                egui::Frame::new()
                                    .fill(palette.card_bg)
                                    .stroke(Stroke::new(1.0, palette.border_subtle))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(10, 8))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(endpoint)
                                                    .strong()
                                                    .color(palette.text_primary),
                                            );
                                            if let Some(subj) = pin
                                                .subject
                                                .as_deref()
                                                .filter(|s| !s.trim().is_empty())
                                            {
                                                ui.label(
                                                    RichText::new(subj)
                                                        .small()
                                                        .color(palette.text_secondary),
                                                );
                                            }
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if ui
                                                        .small_button(
                                                            RichText::new("Revoke")
                                                                .color(palette.danger),
                                                        )
                                                        .on_hover_text(
                                                            "Unpin this certificate; next connect will re-prompt",
                                                        )
                                                        .clicked()
                                                    {
                                                        actions.revoke_endpoint =
                                                            Some(endpoint.clone());
                                                        self.notice = Some(format!(
                                                            "Revoked pinned certificate for {endpoint}."
                                                        ));
                                                    }
                                                    if ui
                                                        .small_button("Copy SHA-256")
                                                        .clicked()
                                                    {
                                                        ui.ctx().copy_text(formatted.clone());
                                                        self.notice = Some(format!(
                                                            "Copied SHA-256 fingerprint for {endpoint}."
                                                        ));
                                                    }
                                                },
                                            );
                                        });
                                        ui.add_space(3.0);
                                        ui.label(
                                            RichText::new(&formatted)
                                                .monospace()
                                                .size(11.0)
                                                .color(palette.text_muted),
                                        );
                                    });
                                ui.add_space(6.0);
                            }
                        });
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if !store.pins.is_empty() {
                        if self.confirm_clear_all {
                            ui.label(
                                RichText::new("Revoke every pinned certificate?")
                                    .small()
                                    .color(palette.danger),
                            );
                            if ui
                                .button(RichText::new("Yes, Revoke All").color(palette.danger))
                                .clicked()
                            {
                                actions.revoke_all = true;
                                self.confirm_clear_all = false;
                                self.notice =
                                    Some("All pinned certificates revoked.".to_owned());
                            }
                            if ui.button("Cancel").clicked() {
                                self.confirm_clear_all = false;
                            }
                        } else if ui
                            .button(RichText::new("Revoke All…").color(palette.danger))
                            .clicked()
                        {
                            self.confirm_clear_all = true;
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Close").clicked() {
                            close_clicked = true;
                        }
                    });
                });
            });

        self.open = keep_open && !close_clicked;
        if !self.open {
            self.confirm_clear_all = false;
        }
        actions
    }
}
