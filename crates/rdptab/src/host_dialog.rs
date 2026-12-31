//! Interactive `egui` modal for adding, editing, and deleting saved `hosts.toml`
//! entries (strictly zero plaintext passwords).

use std::path::PathBuf;

use egui::{Align2, Color32, CornerRadius, Margin, RichText, Stroke, Vec2};
use rdptab_core::{
    AuthMode, CredentialEntry, HostEntry, ScaleMode, TransportKind, hosts::split_host_port,
    normalize_folder_path, normalize_tags,
};
use rdptab_platform::{native_folder_picker_available, pick_folder};

use crate::hyperv_ui::HyperVDiscoveryState;

/// Whether the host editor modal is creating a new host or modifying an existing one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostEditorMode {
    /// Creating a new saved host in `hosts.toml`.
    Add,
    /// Editing an existing saved host identified by `original_id`.
    Edit { original_id: String },
}

/// Outcome returned by [`HostEditorDialogState::show`] when the user completes an action.
#[derive(Debug, Clone)]
pub enum HostEditorOutcome {
    /// Persist the validated [`HostEntry`] into `hosts.toml`.
    Save(Box<HostEntry>),
    /// Delete the saved host matching `host_id` from `hosts.toml`.
    Delete { host_id: String },
    /// Close without saving changes.
    Cancel,
}

/// Modal editor state for adding or editing a saved `HostEntry`.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct HostEditorDialogState {
    /// Add vs Edit mode.
    pub mode: HostEditorMode,
    /// Display name.
    pub name: String,
    /// Nested folder path (e.g. `"Homelab/Windows"`).
    pub folder: String,
    /// Hostname or IP address.
    pub address: String,
    /// TCP port string (validated as `1..=65535`).
    pub port_text: String,
    /// Optional username (never a password).
    pub username: String,
    /// Optional domain / workgroup.
    pub domain: String,
    /// Optional ID of a named reusable credential from `hosts.toml`.
    pub credential_id: Option<String>,
    /// Reusable credentials available for assignment in the dropdown.
    pub available_credentials: Vec<CredentialEntry>,
    /// Optional RD Gateway (`MS-TSGU`) hostname.
    pub gateway: String,
    /// Preferred authentication mode.
    pub auth: AuthMode,
    /// Preferred scaling / dynamic resize mode.
    pub scale_mode: ScaleMode,
    /// Whether Hyper-V `VMConnect` transport is selected.
    pub is_vmconnect: bool,
    /// Hyper-V VM GUID when `is_vmconnect == true`.
    pub vm_id: String,
    /// Hyper-V Enhanced Session mode toggle.
    pub vm_enhanced: bool,
    /// Enable clipboard sync when active.
    pub clipboard: bool,
    /// Enable audio playback when active.
    pub audio: bool,
    /// Explicit local directories shared over `rdpdr` (never `*`).
    pub shared_folders: Vec<PathBuf>,
    /// Text input buffer for adding a new shared folder path.
    pub new_shared_folder: String,
    /// Comma-separated tag list.
    pub tags_text: String,
    /// Existing folder paths offered as quick-pick chips.
    pub existing_folders: Vec<String>,
    /// Inline validation error banner.
    pub validation_error: Option<String>,
    /// Two-step delete confirmation state.
    pub confirm_delete: bool,
    focus_requested: bool,
}

impl HostEditorDialogState {
    /// Creates an Add Host modal, optionally pre-filled from a Quick Connect or `.rdp` entry.
    pub fn new_add(
        prefill: Option<&HostEntry>,
        existing_folders: Vec<String>,
        available_credentials: Vec<CredentialEntry>,
    ) -> Self {
        let mut state = match prefill {
            Some(entry) => Self::from_entry(
                HostEditorMode::Add,
                entry,
                existing_folders,
                available_credentials,
            ),
            None => Self {
                mode: HostEditorMode::Add,
                name: String::new(),
                folder: String::new(),
                address: String::new(),
                port_text: "3389".to_owned(),
                username: String::new(),
                domain: String::new(),
                credential_id: None,
                available_credentials,
                gateway: String::new(),
                auth: AuthMode::SspiSso,
                scale_mode: ScaleMode::FitResize,
                is_vmconnect: false,
                vm_id: String::new(),
                vm_enhanced: true,
                clipboard: true,
                audio: true,
                shared_folders: Vec::new(),
                new_shared_folder: String::new(),
                tags_text: String::new(),
                existing_folders,
                validation_error: None,
                confirm_delete: false,
                focus_requested: false,
            },
        };
        // Avoid carrying over synthetic `Imported .rdp` placeholder folder when cloning `.rdp` to library.
        if state.folder.eq_ignore_ascii_case("Imported .rdp") {
            state.folder.clear();
        }
        state
    }

    /// Creates an Edit Host modal populated from an existing saved host.
    pub fn new_edit(
        entry: &HostEntry,
        existing_folders: Vec<String>,
        available_credentials: Vec<CredentialEntry>,
    ) -> Self {
        Self::from_entry(
            HostEditorMode::Edit {
                original_id: entry.id.clone(),
            },
            entry,
            existing_folders,
            available_credentials,
        )
    }

    fn from_entry(
        mode: HostEditorMode,
        entry: &HostEntry,
        existing_folders: Vec<String>,
        available_credentials: Vec<CredentialEntry>,
    ) -> Self {
        let (is_vmconnect, vm_id, vm_enhanced) = match &entry.transport {
            TransportKind::Standard => (false, String::new(), true),
            TransportKind::HyperVVmConnect {
                vm_id,
                enhanced_mode,
            } => (true, vm_id.clone(), *enhanced_mode),
        };
        Self {
            mode,
            name: entry.name.clone(),
            folder: entry.folder.clone(),
            address: entry.address.clone(),
            port_text: entry.port.to_string(),
            username: entry.username.clone().unwrap_or_default(),
            domain: entry.domain.clone().unwrap_or_default(),
            credential_id: entry.credential_id.clone(),
            available_credentials,
            gateway: entry.gateway.clone().unwrap_or_default(),
            auth: entry.auth,
            scale_mode: entry.scale_mode,
            is_vmconnect,
            vm_id,
            vm_enhanced,
            clipboard: entry.clipboard,
            audio: entry.audio,
            shared_folders: entry.shared_folders.clone(),
            new_shared_folder: String::new(),
            tags_text: entry.tags.join(", "),
            existing_folders,
            validation_error: None,
            confirm_delete: false,
            focus_requested: false,
        }
    }

    /// Validates all form fields and builds a normalized [`HostEntry`].
    pub fn build_host_entry(&self) -> Result<HostEntry, String> {
        let raw_addr = self.address.trim();
        if raw_addr.is_empty() {
            return Err("Host address is required.".to_owned());
        }
        if raw_addr.chars().any(char::is_whitespace) {
            return Err("Host address cannot contain spaces.".to_owned());
        }

        let default_port = if self.is_vmconnect { 2179 } else { 3389 };
        let parsed_port = self
            .port_text
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| "Port must be a valid number between 1 and 65535.".to_owned())?;

        // If the user pasted `host:port` into the address box while port remained at default, split it.
        let (address, port) = if parsed_port == default_port {
            split_host_port(raw_addr, parsed_port)
                .ok_or_else(|| "Host address or port syntax is invalid.".to_owned())?
        } else {
            (raw_addr.to_owned(), parsed_port)
        };

        let transport = if self.is_vmconnect {
            let vm_id = self.vm_id.trim().to_owned();
            if vm_id.is_empty() {
                return Err("Hyper-V VM GUID is required for VMConnect transport.".to_owned());
            }
            TransportKind::HyperVVmConnect {
                vm_id,
                enhanced_mode: self.vm_enhanced,
            }
        } else {
            TransportKind::Standard
        };

        let name = {
            let trimmed = self.name.trim();
            if trimmed.is_empty() {
                address.clone()
            } else {
                trimmed.to_owned()
            }
        };

        let id = match &self.mode {
            HostEditorMode::Add => String::new(),
            HostEditorMode::Edit { original_id } => original_id.clone(),
        };

        let tags = normalize_tags(self.tags_text.split([',', ';']));
        let folder = normalize_folder_path(&self.folder);

        let username = trimmed_nonempty(&self.username);
        let domain = trimmed_nonempty(&self.domain);
        let credential_id = self
            .credential_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let gateway = trimmed_nonempty(&self.gateway);

        Ok(HostEntry {
            id,
            name,
            folder,
            address,
            port,
            username,
            domain,
            credential_id,
            gateway,
            auth: self.auth,
            scale_mode: self.scale_mode,
            transport,
            clipboard: self.clipboard,
            audio: self.audio,
            shared_folders: self.shared_folders.clone(),
            tags,
        })
    }

    /// Renders the Add/Edit Host modal and returns an outcome once the user saves, deletes, or cancels.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        owner_hwnd: Option<isize>,
        hyperv: &HyperVDiscoveryState,
        discover_hyperv_host: &mut Option<String>,
    ) -> Option<HostEditorOutcome> {
        let mut outcome = None;
        let title = match &self.mode {
            HostEditorMode::Add => "Add Saved Host",
            HostEditorMode::Edit { .. } => "Edit Saved Host",
        };

        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .default_width(520.0)
            .min_width(520.0)
            .max_width(520.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .min_scrolled_height(460.0)
                    .max_height(560.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        self.render_validation_banner(ui);
                        self.render_connection_fields(ui);
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(6.0);
                        self.render_auth_and_display(ui, hyperv, discover_hyperv_host);
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(6.0);
                        self.render_shared_folders(ui, owner_hwnd);
                    });

                self.render_footer(ui, &mut outcome);
            });

        outcome
    }

    fn render_validation_banner(&self, ui: &mut egui::Ui) {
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

    fn render_saved_credential_row(&mut self, ui: &mut egui::Ui) {
        ui.label("Saved Credential:");
        let selected_cred_label = match self.credential_id.as_deref() {
            Some(id) => self
                .available_credentials
                .iter()
                .find(|c| c.id == id)
                .map_or_else(
                    || format!("Missing ({id})"),
                    |c| format!("{} ({})", c.name, c.account_display()),
                ),
            None => "None (per-host / prompt)".to_owned(),
        };
        ui.vertical(|ui| {
            egui::ComboBox::from_id_salt("host_editor_saved_cred")
                .width(350.0)
                .selected_text(selected_cred_label)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.credential_id, None, "None (per-host / prompt)");
                    for cred in &self.available_credentials {
                        let label = format!("{} ({})", cred.name, cred.account_display());
                        ui.selectable_value(&mut self.credential_id, Some(cred.id.clone()), label);
                    }
                });
            if self.available_credentials.is_empty() {
                ui.label(
                    RichText::new(
                        "Tip: add reusable accounts in the left sidebar under Credentials.",
                    )
                    .small()
                    .weak(),
                );
            }
        });
        ui.end_row();
    }

    fn render_connection_fields(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("host_editor_conn_grid")
            .num_columns(2)
            .spacing(Vec2::new(12.0, 8.0))
            .show(ui, |ui| {
                ui.label("Display Name:");
                let name_resp = ui.add_sized(
                    Vec2::new(350.0, 24.0),
                    egui::TextEdit::singleline(&mut self.name)
                        .hint_text("e.g. Win11 Build Box (defaults to address)"),
                );
                if !self.focus_requested {
                    name_resp.request_focus();
                    self.focus_requested = true;
                }
                ui.end_row();

                ui.label("Folder:");
                ui.vertical(|ui| {
                    ui.add_sized(
                        Vec2::new(350.0, 24.0),
                        egui::TextEdit::singleline(&mut self.folder)
                            .hint_text("Optional nested path (e.g. Homelab/Windows)"),
                    );
                    if !self.existing_folders.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            for f in &self.existing_folders {
                                if ui.small_button(f).clicked() {
                                    self.folder.clone_from(f);
                                }
                            }
                        });
                    }
                });
                ui.end_row();

                ui.label("Address & Port:");
                ui.horizontal(|ui| {
                    ui.add_sized(
                        Vec2::new(268.0, 24.0),
                        egui::TextEdit::singleline(&mut self.address)
                            .hint_text("hostname or IP (e.g. 192.0.2.10)"),
                    );
                    ui.label(":");
                    ui.add_sized(
                        Vec2::new(66.0, 24.0),
                        egui::TextEdit::singleline(&mut self.port_text).hint_text("3389"),
                    );
                });
                ui.end_row();

                self.render_saved_credential_row(ui);

                let uses_saved_cred = self.credential_id.is_some();
                ui.label("Username:");
                ui.add_enabled(
                    !uses_saved_cred,
                    egui::TextEdit::singleline(&mut self.username)
                        .desired_width(350.0)
                        .hint_text(if uses_saved_cred {
                            "Managed by selected Saved Credential"
                        } else {
                            "Optional account name (never stores passwords)"
                        }),
                );
                ui.end_row();

                ui.label("Domain:");
                ui.add_enabled(
                    !uses_saved_cred,
                    egui::TextEdit::singleline(&mut self.domain)
                        .desired_width(350.0)
                        .hint_text(if uses_saved_cred {
                            "Managed by selected Saved Credential"
                        } else {
                            "Optional Windows domain / workgroup"
                        }),
                );
                ui.end_row();

                ui.label("RD Gateway:");
                ui.add_sized(
                    Vec2::new(350.0, 24.0),
                    egui::TextEdit::singleline(&mut self.gateway)
                        .hint_text("Optional MS-TSGU gateway (e.g. gw.example.invalid)"),
                );
                ui.end_row();

                ui.label("Tags:");
                ui.add_sized(
                    Vec2::new(350.0, 24.0),
                    egui::TextEdit::singleline(&mut self.tags_text)
                        .hint_text("Comma-separated (e.g. prod, sql, win11)"),
                );
                ui.end_row();
            });
    }

    #[allow(clippy::too_many_lines)]
    fn render_auth_and_display(
        &mut self,
        ui: &mut egui::Ui,
        hyperv: &HyperVDiscoveryState,
        discover_hyperv_host: &mut Option<String>,
    ) {
        egui::Grid::new("host_editor_opts_grid")
            .num_columns(2)
            .spacing(Vec2::new(12.0, 8.0))
            .show(ui, |ui| {
                ui.label("Auth Mode:");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.auth, AuthMode::SspiSso, "SSPI + Saved")
                        .on_hover_text(
                            "Uses native Windows SSPI (Kerberos/NTLM) with saved credentials, or passwordless current-user SSO for Hyper-V VMConnect",
                        );
                    ui.selectable_value(
                        &mut self.auth,
                        AuthMode::OsCredentialStore,
                        "OS Cred Store",
                    )
                    .on_hover_text("Automatically sign in using OS Credential Manager");
                    ui.selectable_value(&mut self.auth, AuthMode::Prompt, "Always Prompt")
                        .on_hover_text("Prompt interactively for credentials on every connection");
                });
                ui.end_row();

                ui.label("Display Scale:");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.scale_mode, ScaleMode::FitResize, "Fit & Resize");
                    ui.selectable_value(&mut self.scale_mode, ScaleMode::SmartScale, "Smart Scale");
                    ui.selectable_value(&mut self.scale_mode, ScaleMode::OneToOne, "1:1 Pixels");
                });
                ui.end_row();

                ui.label("Transport:");
                ui.horizontal(|ui| {
                    if ui
                        .selectable_label(!self.is_vmconnect, "Standard RDP")
                        .clicked()
                    {
                        self.is_vmconnect = false;
                        if self.port_text.trim() == "2179" {
                            "3389".clone_into(&mut self.port_text);
                        }
                    }
                    if ui
                        .selectable_label(self.is_vmconnect, "Hyper-V VMConnect")
                        .clicked()
                    {
                        self.is_vmconnect = true;
                        if self.port_text.trim() == "3389" {
                            "2179".clone_into(&mut self.port_text);
                        }
                    }
                });
                ui.end_row();

                if self.is_vmconnect {
                    ui.label("Hyper-V VM GUID:");
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.add_sized(
                                Vec2::new(248.0, 24.0),
                                egui::TextEdit::singleline(&mut self.vm_id)
                                    .hint_text("11111111-2222-3333-4444-555555555555"),
                            );
                            #[cfg(windows)]
                            {
                                let target_host = if self.address.trim().is_empty() {
                                    "localhost".to_owned()
                                } else {
                                    self.address.trim().to_owned()
                                };
                                if ui
                                    .add_enabled(
                                        !hyperv.loading,
                                        egui::Button::new(if hyperv.loading {
                                            "Scanning…"
                                        } else {
                                            "Discover VMs"
                                        }),
                                    )
                                    .on_hover_text(format!(
                                        "Query Hyper-V VMs on `{target_host}` via native WMI"
                                    ))
                                    .clicked()
                                {
                                    *discover_hyperv_host = Some(target_host);
                                }
                            }
                            #[cfg(not(windows))]
                            {
                                let _ = (hyperv, discover_hyperv_host);
                            }
                        });
                        ui.checkbox(&mut self.vm_enhanced, "Request Enhanced Session mode");

                        #[cfg(windows)]
                        {
                            if let Some(err) = hyperv.error.as_deref() {
                                ui.label(
                                    RichText::new(err)
                                        .small()
                                        .color(Color32::from_rgb(251, 191, 36)),
                                );
                            } else if !hyperv.vms.is_empty() {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                                    for vm in &hyperv.vms {
                                        let label = format!("{} ({})", vm.name, vm.state.label());
                                        let selected =
                                            self.vm_id.trim().eq_ignore_ascii_case(&vm.vm_id);
                                        if ui
                                            .selectable_label(
                                                selected,
                                                RichText::new(label).small(),
                                            )
                                            .on_hover_text(&vm.vm_id)
                                            .clicked()
                                        {
                                            self.vm_id.clone_from(&vm.vm_id);
                                            self.vm_enhanced = vm.enhanced_session_supported;
                                            if self.name.trim().is_empty() {
                                                self.name.clone_from(&vm.name);
                                            }
                                            if self.address.trim().is_empty() {
                                                self.address.clone_from(&vm.host);
                                            }
                                        }
                                    }
                                });
                            }
                        }
                    });
                    ui.end_row();
                }

                ui.label("Channels:");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.clipboard, "Clipboard (active tab)");
                    ui.checkbox(&mut self.audio, "Audio (active tab)");
                });
                ui.end_row();
            });

        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Security: Passwords are never saved in hosts.toml — use OS SSO, Credential Manager, or ephemeral prompt.",
            )
            .small()
            .weak(),
        );
    }

    fn render_shared_folders(&mut self, ui: &mut egui::Ui, owner_hwnd: Option<isize>) {
        ui.label(RichText::new("Shared Local Folders (rdpdr, opt-in only)").strong());
        if self.shared_folders.is_empty() {
            ui.label(
                RichText::new("No local folders shared with this host.")
                    .small()
                    .weak(),
            );
        } else {
            let mut remove_idx = None;
            for (idx, path) in self.shared_folders.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(path.display().to_string())
                            .monospace()
                            .small(),
                    );
                    if !path.is_dir() {
                        ui.label(
                            RichText::new("(not found locally)")
                                .small()
                                .color(Color32::from_rgb(251, 191, 36)),
                        );
                    }
                    if ui
                        .small_button("×")
                        .on_hover_text("Remove folder share")
                        .clicked()
                    {
                        remove_idx = Some(idx);
                    }
                });
            }
            if let Some(idx) = remove_idx {
                self.shared_folders.remove(idx);
            }
        }

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let folder_edit = ui.add_sized(
                Vec2::new(340.0, 24.0),
                egui::TextEdit::singleline(&mut self.new_shared_folder)
                    .hint_text("Local folder path to redirect…"),
            );
            let add_enter =
                folder_edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (ui.button("Add").clicked() || add_enter)
                && !self.new_shared_folder.trim().is_empty()
            {
                self.push_shared_folder(PathBuf::from(self.new_shared_folder.trim()));
                self.new_shared_folder.clear();
            }
            if native_folder_picker_available()
                && ui
                    .button("Browse…")
                    .on_hover_text("Pick a local folder to share over RDPDR")
                    .clicked()
                && let Some(picked) =
                    pick_folder("Select Folder to Share with Remote Host", owner_hwnd)
            {
                self.push_shared_folder(picked);
            }
        });
    }

    fn push_shared_folder(&mut self, dir: PathBuf) {
        let key = dir
            .to_string_lossy()
            .trim_end_matches(['/', '\\'])
            .replace('\\', "/")
            .to_ascii_lowercase();
        let dup = self.shared_folders.iter().any(|existing| {
            existing
                .to_string_lossy()
                .trim_end_matches(['/', '\\'])
                .replace('\\', "/")
                .to_ascii_lowercase()
                == key
        });
        if !dup && !key.is_empty() {
            self.shared_folders.push(dir);
        }
    }

    fn render_footer(&mut self, ui: &mut egui::Ui, outcome: &mut Option<HostEditorOutcome>) {
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);

        let escape_pressed = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let ctrl_enter = ui.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::Enter));

        ui.horizontal(|ui| {
            if let HostEditorMode::Edit { original_id } = &self.mode {
                let id_clone = original_id.clone();
                if self.confirm_delete {
                    if ui
                        .button(
                            RichText::new("Confirm Delete")
                                .color(Color32::from_rgb(248, 113, 113))
                                .strong(),
                        )
                        .clicked()
                    {
                        *outcome = Some(HostEditorOutcome::Delete { host_id: id_clone });
                    }
                    if ui.button("Keep").clicked() {
                        self.confirm_delete = false;
                    }
                } else if ui
                    .button(RichText::new("Delete").color(Color32::from_rgb(248, 113, 113)))
                    .clicked()
                {
                    self.confirm_delete = true;
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let save_label = match self.mode {
                    HostEditorMode::Add => "Add Host",
                    HostEditorMode::Edit { .. } => "Save Changes",
                };
                if (ui.button(save_label).clicked() || ctrl_enter) && outcome.is_none() {
                    match self.build_host_entry() {
                        Ok(entry) => {
                            self.validation_error = None;
                            *outcome = Some(HostEditorOutcome::Save(Box::new(entry)));
                        }
                        Err(msg) => {
                            self.validation_error = Some(msg);
                        }
                    }
                }
                if (ui.button("Cancel").clicked() || escape_pressed) && outcome.is_none() {
                    *outcome = Some(HostEditorOutcome::Cancel);
                }
            });
        });
    }
}

fn trimmed_nonempty(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_builds_standard_and_vmconnect_entries() {
        let mut dlg = HostEditorDialogState::new_add(
            None,
            vec!["Lab".to_owned()],
            vec![CredentialEntry {
                id: "lab-admin".to_owned(),
                name: "Lab Admin".to_owned(),
                username: "admin".to_owned(),
                domain: Some("LAB".to_owned()),
            }],
        );
        assert!(dlg.build_host_entry().is_err());

        dlg.address = "win-01.example.invalid:3391".to_owned();
        dlg.folder = " /Lab \\ Win11 / ".to_owned();
        dlg.tags_text = "prod, #win11, PROD".to_owned();
        dlg.gateway = "gw.example.invalid".to_owned();
        dlg.credential_id = Some("lab-admin".to_owned());
        dlg.auth = AuthMode::OsCredentialStore;
        dlg.scale_mode = ScaleMode::SmartScale;
        dlg.push_shared_folder(PathBuf::from("C:\\Share"));
        dlg.push_shared_folder(PathBuf::from("C:/Share/"));

        let entry = dlg.build_host_entry().unwrap();
        assert_eq!(entry.name, "win-01.example.invalid");
        assert_eq!(entry.address, "win-01.example.invalid");
        assert_eq!(entry.port, 3391);
        assert_eq!(entry.folder, "Lab/Win11");
        assert_eq!(entry.tags, vec!["prod", "win11"]);
        assert_eq!(entry.credential_id.as_deref(), Some("lab-admin"));
        assert_eq!(entry.gateway.as_deref(), Some("gw.example.invalid"));
        assert_eq!(entry.auth, AuthMode::OsCredentialStore);
        assert_eq!(entry.scale_mode, ScaleMode::SmartScale);
        assert_eq!(entry.shared_folders.len(), 1);

        // VMConnect requires a non-empty VM GUID.
        dlg.is_vmconnect = true;
        assert!(dlg.build_host_entry().is_err());
        dlg.vm_id = "11111111-2222-3333-4444-555555555555".to_owned();
        let vm_entry = dlg.build_host_entry().unwrap();
        assert!(matches!(
            vm_entry.transport,
            TransportKind::HyperVVmConnect {
                enhanced_mode: true,
                ..
            }
        ));
    }
}
