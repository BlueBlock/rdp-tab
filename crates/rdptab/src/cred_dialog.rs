//! Interactive `egui` modal for adding, editing, and deleting named reusable
//! credentials (metadata in `hosts.toml`; password strictly in the OS credential store).

use egui::{Align2, Color32, CornerRadius, Margin, RichText, Stroke, Vec2};
use rdptab_core::CredentialEntry;
use zeroize::Zeroizing;

/// Whether the credential editor modal is creating a new entry or modifying an existing one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredEditorMode {
    /// Creating a new named reusable credential.
    Add,
    /// Editing an existing credential identified by `original_id`.
    Edit {
        /// Stable ID in `hosts.toml`.
        original_id: String,
        /// Number of saved hosts currently linked to this credential.
        linked_host_count: usize,
    },
}

/// Validated outcome emitted by [`CredEditorDialogState::show`].
pub enum CredEditorOutcome {
    /// Save metadata in `hosts.toml` and store `new_password` (when provided) in the OS store.
    Save {
        /// Normalized metadata entry (never contains a password).
        entry: CredentialEntry,
        /// New password to persist to OS Credential Manager (`Some` on Add, optional on Edit).
        new_password: Option<Zeroizing<String>>,
    },
    /// Delete both the OS credential store secret and the `hosts.toml` metadata entry.
    Delete {
        /// Stable credential ID to delete.
        cred_id: String,
    },
    /// Close without saving changes.
    Cancel,
}

/// Modal editor state for creating or updating a named reusable credential.
#[allow(clippy::struct_excessive_bools)]
pub struct CredEditorDialogState {
    /// Add vs Edit mode.
    pub mode: CredEditorMode,
    /// Human-friendly credential name (e.g. `"Homelab Admin"`).
    pub name: String,
    /// Optional Windows domain / workgroup.
    pub domain: String,
    /// Account username (required).
    pub username: String,
    /// Masked password buffer (zeroized on drop; optional when editing an existing secret).
    pub password: Zeroizing<String>,
    /// Whether the current platform has a working native OS credential store.
    pub os_store_supported: bool,
    /// Display name of the backing OS store (e.g. `"Windows Credential Manager"`).
    pub os_store_label: String,
    /// Whether a password is already present in the OS store for this credential.
    pub has_existing_secret: bool,
    /// Inline validation or persistence error banner.
    pub validation_error: Option<String>,
    /// Two-step delete confirmation toggle.
    pub confirm_delete: bool,
    focus_requested: bool,
}

impl CredEditorDialogState {
    /// Creates an Add Credential modal.
    pub fn new_add(os_store_supported: bool, os_store_label: String) -> Self {
        Self {
            mode: CredEditorMode::Add,
            name: String::new(),
            domain: String::new(),
            username: String::new(),
            password: Zeroizing::new(String::new()),
            os_store_supported,
            os_store_label,
            has_existing_secret: false,
            validation_error: None,
            confirm_delete: false,
            focus_requested: false,
        }
    }

    /// Creates an Edit Credential modal pre-populated from an existing [`CredentialEntry`].
    pub fn new_edit(
        entry: &CredentialEntry,
        linked_host_count: usize,
        os_store_supported: bool,
        os_store_label: String,
        has_existing_secret: bool,
    ) -> Self {
        Self {
            mode: CredEditorMode::Edit {
                original_id: entry.id.clone(),
                linked_host_count,
            },
            name: entry.name.clone(),
            domain: entry.domain.clone().unwrap_or_default(),
            username: entry.username.clone(),
            password: Zeroizing::new(String::new()),
            os_store_supported,
            os_store_label,
            has_existing_secret,
            validation_error: None,
            confirm_delete: false,
            focus_requested: false,
        }
    }

    /// Validates all form inputs and returns `(CredentialEntry, Option<Zeroizing<String>>)`.
    pub fn build_submission(
        &mut self,
    ) -> Result<(CredentialEntry, Option<Zeroizing<String>>), String> {
        if !self.os_store_supported {
            return Err(format!(
                "Reusable saved credentials require a supported OS credential store ({}).",
                self.os_store_label
            ));
        }

        let username = self.username.trim().to_owned();
        if username.is_empty() {
            return Err("Username is required.".to_owned());
        }

        let domain = {
            let trimmed = self.domain.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };

        let name = {
            let trimmed = self.name.trim();
            if trimmed.is_empty() {
                match domain.as_deref() {
                    Some(dom) => format!("{dom}\\{username}"),
                    None => username.clone(),
                }
            } else {
                trimmed.to_owned()
            }
        };

        let needs_password = matches!(self.mode, CredEditorMode::Add) || !self.has_existing_secret;
        if needs_password && self.password.is_empty() {
            return Err(
                "Password is required (it will be stored securely in the OS credential store)."
                    .to_owned(),
            );
        }

        let id = match &self.mode {
            CredEditorMode::Add => String::new(),
            CredEditorMode::Edit { original_id, .. } => original_id.clone(),
        };

        let new_password = if self.password.is_empty() {
            None
        } else {
            Some(std::mem::replace(
                &mut self.password,
                Zeroizing::new(String::new()),
            ))
        };

        Ok((
            CredentialEntry {
                id,
                name,
                username,
                domain,
            },
            new_password,
        ))
    }

    /// Renders the Add/Edit Credential modal and returns an outcome once the user acts.
    pub fn show(&mut self, ctx: &egui::Context) -> Option<CredEditorOutcome> {
        let mut outcome = None;
        let title = match &self.mode {
            CredEditorMode::Add => "Add Saved Credential",
            CredEditorMode::Edit { .. } => "Edit Saved Credential",
        };

        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(450.0, 0.0))
            .show(ctx, |ui| {
                self.render_header(ui);
                let submit_via_enter = self.render_fields(ui);
                self.render_footer(ui, submit_via_enter, &mut outcome);
            });

        outcome
    }

    fn render_header(&self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new(format!(
                "Password is stored only in {} (never written to hosts.toml).",
                self.os_store_label
            ))
            .small()
            .weak(),
        );
        if let CredEditorMode::Edit {
            linked_host_count, ..
        } = self.mode
            && linked_host_count > 0
        {
            ui.label(
                RichText::new(format!(
                    "Currently linked to {linked_host_count} saved host{}. Updating here applies to all of them.",
                    if linked_host_count == 1 { "" } else { "s" }
                ))
                .small()
                .color(Color32::from_rgb(147, 197, 253)),
            );
        }
        if matches!(self.mode, CredEditorMode::Edit { .. }) && !self.has_existing_secret {
            ui.add_space(4.0);
            egui::Frame::new()
                .fill(Color32::from_rgb(120, 53, 15))
                .stroke(Stroke::new(1.0, Color32::from_rgb(251, 191, 36)))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(6))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(
                            "No password found in OS Credential Manager on this machine yet — enter one below to store it.",
                        )
                        .small()
                        .color(Color32::WHITE),
                    );
                });
        }
        ui.add_space(6.0);

        if let Some(err) = &self.validation_error {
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

    fn render_fields(&mut self, ui: &mut egui::Ui) -> bool {
        let mut submit_via_enter = false;
        let pw_hint =
            if matches!(self.mode, CredEditorMode::Edit { .. }) && self.has_existing_secret {
                "Leave blank to keep saved password"
            } else {
                "Password (stored in OS Credential Manager)"
            };

        egui::Grid::new("cred_editor_grid")
            .num_columns(2)
            .spacing(Vec2::new(12.0, 8.0))
            .show(ui, |ui| {
                ui.label("Name:");
                let name_resp = ui.add_sized(
                    Vec2::new(310.0, 24.0),
                    egui::TextEdit::singleline(&mut self.name)
                        .hint_text("e.g. Homelab Admin (defaults to account)"),
                );
                if !self.focus_requested {
                    name_resp.request_focus();
                    self.focus_requested = true;
                }
                if name_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit_via_enter = true;
                }
                ui.end_row();

                ui.label("Domain:");
                let dom_resp = ui.add_sized(
                    Vec2::new(310.0, 24.0),
                    egui::TextEdit::singleline(&mut self.domain)
                        .hint_text("Optional Windows domain / workgroup"),
                );
                if dom_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit_via_enter = true;
                }
                ui.end_row();

                ui.label("Username:");
                let user_resp = ui.add_sized(
                    Vec2::new(310.0, 24.0),
                    egui::TextEdit::singleline(&mut self.username).hint_text("user or user@domain"),
                );
                if user_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit_via_enter = true;
                }
                ui.end_row();

                ui.label("Password:");
                let pass_resp = ui.add_sized(
                    Vec2::new(310.0, 24.0),
                    egui::TextEdit::singleline(&mut *self.password)
                        .password(true)
                        .hint_text(pw_hint),
                );
                if pass_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit_via_enter = true;
                }
                ui.end_row();
            });
        submit_via_enter
    }

    fn render_footer(
        &mut self,
        ui: &mut egui::Ui,
        submit_via_enter: bool,
        outcome: &mut Option<CredEditorOutcome>,
    ) {
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);

        let escape_pressed = ui.input(|i| i.key_pressed(egui::Key::Escape));

        ui.horizontal(|ui| {
            if let CredEditorMode::Edit {
                original_id,
                linked_host_count,
            } = &self.mode
            {
                let original_id = original_id.clone();
                let linked_host_count = *linked_host_count;
                if self.confirm_delete {
                    let confirm_label = if linked_host_count > 0 {
                        format!("Confirm Delete (unlinks {linked_host_count})")
                    } else {
                        "Confirm Delete".to_owned()
                    };
                    if ui
                        .button(
                            RichText::new(confirm_label).color(Color32::from_rgb(248, 113, 113)),
                        )
                        .clicked()
                    {
                        *outcome = Some(CredEditorOutcome::Delete {
                            cred_id: original_id,
                        });
                    }
                    if ui.small_button("Keep").clicked() {
                        self.confirm_delete = false;
                    }
                } else if ui
                    .button(RichText::new("Delete").color(Color32::from_rgb(248, 113, 113)))
                    .on_hover_text("Remove from hosts.toml and Windows Credential Manager")
                    .clicked()
                {
                    self.confirm_delete = true;
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let save_label = match self.mode {
                    CredEditorMode::Add => "Save Credential",
                    CredEditorMode::Edit { .. } => "Save Changes",
                };
                if (ui.button(save_label).clicked() || submit_via_enter) && outcome.is_none() {
                    match self.build_submission() {
                        Ok((entry, new_password)) => {
                            *outcome = Some(CredEditorOutcome::Save {
                                entry,
                                new_password,
                            });
                        }
                        Err(msg) => {
                            self.validation_error = Some(msg);
                        }
                    }
                }
                if (ui.button("Cancel").clicked() || escape_pressed) && outcome.is_none() {
                    *outcome = Some(CredEditorOutcome::Cancel);
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_add_and_allows_blank_password_when_editing_existing_secret() {
        let mut add = CredEditorDialogState::new_add(true, "Windows Credential Manager".to_owned());
        assert!(add.build_submission().is_err());

        add.username = "admin".to_owned();
        add.domain = "LAB".to_owned();
        assert!(add.build_submission().is_err()); // password required on add

        *add.password = "s3cret!".to_owned();
        let (entry, pw) = add.build_submission().unwrap();
        assert_eq!(entry.name, "LAB\\admin");
        assert_eq!(entry.username, "admin");
        assert_eq!(entry.domain.as_deref(), Some("LAB"));
        assert_eq!(pw.as_deref().map(String::as_str), Some("s3cret!"));
        assert!(add.password.is_empty()); // moved out cleanly

        let existing = CredentialEntry {
            id: "lab-admin".to_owned(),
            name: "Lab Admin".to_owned(),
            username: "admin".to_owned(),
            domain: Some("LAB".to_owned()),
        };
        let mut edit = CredEditorDialogState::new_edit(
            &existing,
            2,
            true,
            "Windows Credential Manager".to_owned(),
            true,
        );
        edit.name = "Homelab Domain Admin".to_owned();
        let (updated, updated_pw) = edit.build_submission().unwrap();
        assert_eq!(updated.id, "lab-admin");
        assert_eq!(updated.name, "Homelab Domain Admin");
        assert!(updated_pw.is_none()); // blank preserves existing OS store secret
    }
}
