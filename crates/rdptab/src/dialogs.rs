//! Interactive `egui` modals for ephemeral credential authentication and
//! TLS Trust-On-First-Use (TOFU) certificate inspection.
//!
//! Password buffers are stored exclusively in [`Zeroizing<String>`] and wiped
//! when submitted, cancelled, or dropped.

use egui::{Align2, Color32, CornerRadius, Margin, RichText, Stroke, Vec2};
use rdptab_core::{CredentialEntry, HostEntry, TabId};
use rdptab_engine::{SessionCredentials, TlsCertPrompt, TlsPromptResponder, TlsTrustDecision};
use zeroize::Zeroizing;

/// OS credential store display & persistence capabilities shown inside [`AuthDialogState`].
#[allow(clippy::struct_excessive_bools)]
struct OsStoreUiState {
    supported: bool,
    label: String,
    has_saved: bool,
    remember: bool,
    save_as_reusable: bool,
    reusable_name: String,
}

/// Submitted credentials returned by [`AuthDialogOutcome::Submit`].
pub struct AuthSubmission {
    /// Tab initiating or retrying the session.
    pub tab_id: TabId,
    /// Target host configuration.
    pub host: HostEntry,
    /// Ephemeral zeroized credentials.
    pub credentials: SessionCredentials,
    /// Whether the user opted to persist credentials in the native OS store.
    pub remember: bool,
    /// Optional name when saving this manual sign-in as a new reusable credential in the sidebar.
    pub save_as_reusable_name: Option<String>,
    /// Whether to link a newly saved reusable credential to `host` in `hosts.toml`.
    pub link_to_host: bool,
}

/// Interactive authentication dialog state for a pending or failed tab connection.
pub struct AuthDialogState {
    /// Tab waiting for credentials.
    pub tab_id: TabId,
    /// Target host configuration.
    pub host: HostEntry,
    /// Optional domain / workgroup field.
    pub domain: String,
    /// Username input field.
    pub username: String,
    /// Ephemeral masked password input buffer (zeroized on drop).
    pub password: Zeroizing<String>,
    os_store: OsStoreUiState,
    /// Saved reusable credentials available from the sidebar library.
    saved_credentials: Vec<CredentialEntry>,
    /// Currently selected reusable credential ID (when not entering manually).
    selected_credential_id: Option<String>,
    /// Whether `host` exists in `hosts.toml` and can be linked to a reusable credential.
    can_link_to_host: bool,
    /// Whether to persist `host.credential_id` when using or creating a reusable credential.
    link_to_host: bool,
    /// Optional authentication error banner from a previous attempt.
    pub error_banner: Option<String>,
    focus_requested: bool,
}

/// Action emitted by [`AuthDialogState::show`].
pub enum AuthDialogOutcome {
    /// User submitted manual credentials to initiate/retry the live RDP session.
    Submit(Box<AuthSubmission>),
    /// User selected an existing reusable credential from the sidebar credential library.
    UseSavedCredential {
        /// Tab initiating or retrying the session.
        tab_id: TabId,
        /// Target host configuration.
        host: Box<HostEntry>,
        /// Selected reusable credential ID.
        credential_id: String,
        /// Whether to link this reusable credential to `host` in `hosts.toml`.
        link_to_host: bool,
    },
    /// User requested removing stored credentials from the OS store for this endpoint.
    ForgetSaved { endpoint: String },
    /// User cancelled authentication.
    Cancel { tab_id: TabId },
}

impl AuthDialogState {
    /// Creates a new interactive authentication modal pre-populated from `host`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        tab_id: TabId,
        host: HostEntry,
        default_username: Option<String>,
        os_store_supported: bool,
        os_store_label: String,
        has_saved_credential: bool,
        saved_credentials: Vec<CredentialEntry>,
        can_link_to_host: bool,
        error_banner: Option<String>,
    ) -> Self {
        let linked_cred = host
            .credential_id
            .as_deref()
            .and_then(|id| saved_credentials.iter().find(|c| c.id == id));
        let username = linked_cred
            .map(|c| c.username.clone())
            .or_else(|| host.username.clone())
            .or(default_username)
            .unwrap_or_default();
        let domain = linked_cred
            .and_then(|c| c.domain.clone())
            .or_else(|| host.domain.clone())
            .unwrap_or_default();
        Self {
            tab_id,
            host,
            domain,
            username,
            password: Zeroizing::new(String::new()),
            os_store: OsStoreUiState {
                supported: os_store_supported,
                label: os_store_label,
                has_saved: has_saved_credential,
                remember: os_store_supported && has_saved_credential,
                save_as_reusable: false,
                reusable_name: String::new(),
            },
            saved_credentials,
            selected_credential_id: None,
            can_link_to_host,
            link_to_host: can_link_to_host,
            error_banner,
            focus_requested: false,
        }
    }

    /// Renders the modal dialog and returns an outcome once the user submits, forgets, or cancels.
    pub fn show(&mut self, ctx: &egui::Context) -> Option<AuthDialogOutcome> {
        let mut outcome = None;
        let endpoint = self.host.endpoint();

        egui::Window::new(format!("Sign in — {}", self.host.name))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(430.0, 0.0))
            .show(ctx, |ui| {
                self.render_header(ui, &endpoint);
                let submit_via_enter = self.render_fields(ui);
                self.render_footer(ui, &endpoint, submit_via_enter, &mut outcome);
            });

        outcome
    }

    fn render_header(&self, ui: &mut egui::Ui, endpoint: &str) {
        ui.label(
            RichText::new(format!("Target: {endpoint}"))
                .small()
                .color(Color32::from_rgb(147, 197, 253)),
        );
        if let Some(gw) = &self.host.gateway {
            ui.label(RichText::new(format!("RD Gateway: {gw}")).small().weak());
        }
        #[cfg(windows)]
        ui.label(
            RichText::new("Auth engine: Windows Native SSPI (Negotiate / Kerberos / NTLM)")
                .small()
                .weak(),
        );
        ui.add_space(6.0);

        if let Some(err) = &self.error_banner {
            egui::Frame::new()
                .fill(Color32::from_rgb(127, 29, 29))
                .stroke(Stroke::new(1.0, Color32::from_rgb(248, 113, 113)))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(8))
                .show(ui, |ui| {
                    ui.label(RichText::new(err).color(Color32::WHITE).small());
                });
            ui.add_space(6.0);
        }
    }

    fn render_saved_credential_picker(&mut self, ui: &mut egui::Ui) -> Option<bool> {
        if !self.saved_credentials.is_empty() {
            let selected_label = match self.selected_credential_id.as_deref() {
                Some(id) => self
                    .saved_credentials
                    .iter()
                    .find(|c| c.id == id)
                    .map_or_else(
                        || "Enter manually".to_owned(),
                        |c| format!("{} ({})", c.name, c.account_display()),
                    ),
                None => "Enter manually".to_owned(),
            };
            ui.horizontal(|ui| {
                ui.label("Saved Cred:");
                egui::ComboBox::from_id_salt("auth_dialog_saved_cred")
                    .width(290.0)
                    .selected_text(selected_label)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.selected_credential_id,
                            None,
                            "Enter manually",
                        );
                        for cred in &self.saved_credentials {
                            let label = format!("{} ({})", cred.name, cred.account_display());
                            ui.selectable_value(
                                &mut self.selected_credential_id,
                                Some(cred.id.clone()),
                                label,
                            );
                        }
                    });
            });
            ui.add_space(6.0);
        }

        let selected_id = self.selected_credential_id.as_deref()?;
        let cred = self
            .saved_credentials
            .iter()
            .find(|c| c.id == selected_id)?;
        ui.label(
            RichText::new(format!(
                "Sign in as {} using saved credential '{}'.",
                cred.account_display(),
                cred.name
            ))
            .small()
            .color(Color32::from_rgb(147, 197, 253)),
        );
        if self.can_link_to_host {
            ui.add_space(4.0);
            ui.checkbox(
                &mut self.link_to_host,
                format!(
                    "Assign '{}' to '{}' for 1-click reconnects",
                    cred.name, self.host.name
                ),
            );
        }
        Some(ui.input(|i| i.key_pressed(egui::Key::Enter)))
    }

    fn render_fields(&mut self, ui: &mut egui::Ui) -> bool {
        if let Some(submit_via_enter) = self.render_saved_credential_picker(ui) {
            return submit_via_enter;
        }
        let mut submit_via_enter = false;

        egui::Grid::new("auth_dialog_grid")
            .num_columns(2)
            .spacing(Vec2::new(12.0, 8.0))
            .show(ui, |ui| {
                ui.label("Domain:");
                let dom = ui.add_sized(
                    Vec2::new(290.0, 24.0),
                    egui::TextEdit::singleline(&mut self.domain)
                        .hint_text("Optional (or DOMAIN\\user)"),
                );
                if dom.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit_via_enter = true;
                }
                ui.end_row();

                ui.label("Username:");
                let user_resp = ui.add_sized(
                    Vec2::new(290.0, 24.0),
                    egui::TextEdit::singleline(&mut self.username).hint_text("user or user@domain"),
                );
                if !self.focus_requested && self.username.trim().is_empty() {
                    user_resp.request_focus();
                    self.focus_requested = true;
                }
                if user_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit_via_enter = true;
                }
                ui.end_row();

                ui.label("Password:");
                let pass_resp = ui.add_sized(
                    Vec2::new(290.0, 24.0),
                    egui::TextEdit::singleline(&mut *self.password)
                        .password(true)
                        .hint_text("Password (never saved in config files)"),
                );
                if !self.focus_requested {
                    pass_resp.request_focus();
                    self.focus_requested = true;
                }
                if pass_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit_via_enter = true;
                }
                ui.end_row();
            });

        ui.add_space(6.0);
        if self.os_store.supported {
            ui.checkbox(
                &mut self.os_store.remember,
                format!("Remember in {}", self.os_store.label),
            );
            if self.os_store.remember {
                ui.checkbox(
                    &mut self.os_store.save_as_reusable,
                    "Save as reusable credential in left sidebar",
                );
                if self.os_store.save_as_reusable {
                    ui.horizontal(|ui| {
                        ui.label("Cred Name:");
                        let name_resp = ui.add_sized(
                            Vec2::new(280.0, 22.0),
                            egui::TextEdit::singleline(&mut self.os_store.reusable_name)
                                .hint_text("e.g. Homelab Admin (defaults to account)"),
                        );
                        if name_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            submit_via_enter = true;
                        }
                    });
                    if self.can_link_to_host {
                        ui.checkbox(
                            &mut self.link_to_host,
                            format!("Assign to '{}' for 1-click reconnects", self.host.name),
                        );
                    }
                }
            }
        } else {
            ui.label(
                RichText::new("Credentials stay in zeroized memory only (no plaintext files).")
                    .small()
                    .weak(),
            );
        }
        submit_via_enter
    }

    fn render_footer(
        &mut self,
        ui: &mut egui::Ui,
        endpoint: &str,
        submit_via_enter: bool,
        outcome: &mut Option<AuthDialogOutcome>,
    ) {
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);

        let using_saved_pick = self.selected_credential_id.is_some();
        let can_submit =
            using_saved_pick || (!self.username.trim().is_empty() && !self.password.is_empty());
        let escape_pressed = ui.input(|i| i.key_pressed(egui::Key::Escape));

        ui.horizontal(|ui| {
            if !using_saved_pick
                && self.os_store.has_saved
                && ui
                    .button("Forget Saved")
                    .on_hover_text("Delete stored entry from OS credential store")
                    .clicked()
            {
                self.os_store.has_saved = false;
                self.os_store.remember = false;
                *outcome = Some(AuthDialogOutcome::ForgetSaved {
                    endpoint: endpoint.to_owned(),
                });
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let connect_clicked = ui
                    .add_enabled(can_submit, egui::Button::new("Connect"))
                    .clicked();
                if (connect_clicked || (submit_via_enter && can_submit)) && outcome.is_none() {
                    if let Some(cred_id) = self.selected_credential_id.clone() {
                        *outcome = Some(AuthDialogOutcome::UseSavedCredential {
                            tab_id: self.tab_id,
                            host: Box::new(self.host.clone()),
                            credential_id: cred_id,
                            link_to_host: self.can_link_to_host && self.link_to_host,
                        });
                    } else {
                        let domain = {
                            let trimmed = self.domain.trim();
                            (!trimmed.is_empty()).then(|| trimmed.to_owned())
                        };
                        let credentials = SessionCredentials {
                            username: self.username.trim().to_owned(),
                            domain,
                            password: std::mem::replace(
                                &mut self.password,
                                Zeroizing::new(String::new()),
                            ),
                            gateway_username: None,
                            gateway_password: None,
                        };
                        let remember = self.os_store.remember && self.os_store.supported;
                        let save_as_reusable_name = if remember && self.os_store.save_as_reusable {
                            Some(self.os_store.reusable_name.trim().to_owned())
                        } else {
                            None
                        };
                        *outcome = Some(AuthDialogOutcome::Submit(Box::new(AuthSubmission {
                            tab_id: self.tab_id,
                            host: self.host.clone(),
                            credentials,
                            remember,
                            save_as_reusable_name,
                            link_to_host: self.can_link_to_host && self.link_to_host,
                        })));
                    }
                }

                if (ui.button("Cancel").clicked() || escape_pressed) && outcome.is_none() {
                    *outcome = Some(AuthDialogOutcome::Cancel {
                        tab_id: self.tab_id,
                    });
                }
            });
        });
    }
}

/// Interactive TLS TOFU certificate verification modal backed by `rdptab_core::TrustStore`.
pub struct TlsDialogState {
    /// Tab awaiting certificate approval.
    pub tab_id: TabId,
    /// Certificate metadata and SHA-256 fingerprint details.
    pub prompt: Box<TlsCertPrompt>,
    responder: Option<TlsPromptResponder>,
    copied_notice: bool,
}

impl TlsDialogState {
    /// Wraps a pending TLS certificate prompt and its one-shot responder.
    pub fn new(tab_id: TabId, prompt: Box<TlsCertPrompt>, responder: TlsPromptResponder) -> Self {
        Self {
            tab_id,
            prompt,
            responder: Some(responder),
            copied_notice: false,
        }
    }

    /// Renders the TLS verification modal and returns the user's decision once chosen.
    pub fn show(&mut self, ctx: &egui::Context) -> Option<TlsTrustDecision> {
        let mut decision = None;
        let is_mismatch = self.prompt.is_mismatch();
        let title = if is_mismatch {
            "TLS Certificate Changed — Security Warning"
        } else {
            "Verify Remote Server Certificate"
        };

        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(560.0, 0.0))
            .show(ctx, |ui| {
                self.render_banner_and_details(ui, is_mismatch);
                self.render_fingerprints_and_actions(ctx, ui, is_mismatch, &mut decision);
            });

        if let Some(d) = decision
            && let Some(responder) = self.responder.take()
        {
            responder.respond(d);
        }
        decision
    }

    fn render_banner_and_details(&self, ui: &mut egui::Ui, is_mismatch: bool) {
        let (bg, border, headline) = if is_mismatch {
            (
                Color32::from_rgb(127, 29, 29),
                Color32::from_rgb(248, 113, 113),
                "WARNING: This host's TLS certificate does NOT match the pinned fingerprint in known_certs.toml. Proceed only if you expect a certificate rotation.",
            )
        } else {
            (
                Color32::from_rgb(120, 53, 15),
                Color32::from_rgb(251, 191, 36),
                "This server's certificate is not trusted by the OS root store (common for self-signed Windows RDP or homelab certificates). Verify the SHA-256 fingerprint before trusting.",
            )
        };

        egui::Frame::new()
            .fill(bg)
            .stroke(Stroke::new(1.0, border))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::same(8))
            .show(ui, |ui| {
                ui.label(RichText::new(headline).color(Color32::WHITE).small());
            });

        ui.add_space(8.0);

        egui::Grid::new("tls_cert_grid")
            .num_columns(2)
            .spacing(Vec2::new(12.0, 6.0))
            .show(ui, |ui| {
                ui.label(RichText::new("Endpoint:").strong());
                ui.label(&self.prompt.endpoint);
                ui.end_row();

                ui.label(RichText::new("Subject:").strong());
                ui.label(&self.prompt.summary.subject);
                ui.end_row();

                ui.label(RichText::new("Issuer:").strong());
                ui.label(&self.prompt.summary.issuer);
                ui.end_row();

                ui.label(RichText::new("Valid From:").strong());
                ui.label(&self.prompt.summary.not_before);
                ui.end_row();

                ui.label(RichText::new("Valid Until:").strong());
                ui.label(&self.prompt.summary.not_after);
                ui.end_row();

                ui.label(RichText::new("Reason:").strong());
                ui.label(RichText::new(&self.prompt.validation_error).small().weak());
                ui.end_row();
            });
    }

    fn render_fingerprints_and_actions(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        is_mismatch: bool,
        decision: &mut Option<TlsTrustDecision>,
    ) {
        ui.add_space(8.0);
        ui.label(RichText::new("Presented SHA-256 Fingerprint:").strong());
        egui::Frame::new()
            .fill(Color32::from_rgb(17, 24, 39))
            .stroke(Stroke::new(1.0, Color32::from_gray(64)))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.label(
                    RichText::new(&self.prompt.summary.sha256_display)
                        .monospace()
                        .small()
                        .color(Color32::from_rgb(226, 232, 240)),
                );
            });

        if let Some(prev) = &self.prompt.previous_fingerprint {
            ui.add_space(6.0);
            ui.label(
                RichText::new("Previously Pinned SHA-256 Fingerprint:")
                    .strong()
                    .color(Color32::from_rgb(248, 113, 113)),
            );
            ui.label(RichText::new(prev).monospace().small());
        }

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.small_button("Copy SHA-256").clicked() {
                ctx.copy_text(self.prompt.summary.sha256_display.clone());
                self.copied_notice = true;
            }
            if self.copied_notice {
                ui.label(
                    RichText::new("Copied to clipboard")
                        .small()
                        .color(Color32::from_rgb(52, 211, 153)),
                );
            }
        });

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);

        let escape_pressed = ui.input(|i| i.key_pressed(egui::Key::Escape));

        ui.horizontal(|ui| {
            if ui.button("Reject").clicked() || escape_pressed {
                *decision = Some(TlsTrustDecision::Reject);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let pin_label = if is_mismatch {
                    "Trust & Replace Pin"
                } else {
                    "Trust & Pin"
                };
                if ui
                    .button(pin_label)
                    .on_hover_text("Accept and save fingerprint to known_certs.toml")
                    .clicked()
                {
                    *decision = Some(TlsTrustDecision::TrustAndPin);
                }
                if ui
                    .button("Trust Once")
                    .on_hover_text("Accept for this tab session only")
                    .clicked()
                {
                    *decision = Some(TlsTrustDecision::TrustOnce);
                }
            });
        });
    }
}
