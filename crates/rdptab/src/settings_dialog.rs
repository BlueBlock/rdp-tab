//! Categorized Application Settings modal (`Ctrl+,`).
//!
//! Organizes all real, persisted `RDPTab` preferences (startup session restore,
//! closing safety, default scaling, Obsidian Dark / Slate Light theme, default
//! audio & clipboard policies, keyboard grab behavior, and update source/channel)
//! into four clean tabs without storing any passwords or secrets.

use egui::{Color32, CornerRadius, Margin, RichText, Stroke, Vec2};
use rdptab_core::{
    AudioPolicy, ClipboardPolicy, DEFAULT_SIDEBAR_WIDTH, ScaleMode, WindowPlacement,
};
use rdptab_platform::{KeyboardGrabHook, native_folder_picker_available, pick_folder};

use crate::ui_theme::{UiPalette, primary_button};

/// Active section tab inside the Settings modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsSection {
    /// Startup session restore, exit confirmation, defaults, and history.
    #[default]
    General,
    /// Obsidian Dark / Slate Light appearance and sidebar defaults.
    Appearance,
    /// Multi-tab audio/clipboard policies and keyboard grab behavior.
    Sessions,
    /// Update channel/source, pinned TLS certificates, and config paths.
    UpdatesSecurity,
}

impl SettingsSection {
    const ALL: [Self; 4] = [
        Self::General,
        Self::Appearance,
        Self::Sessions,
        Self::UpdatesSecurity,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::General => "General & Startup",
            Self::Appearance => "Appearance",
            Self::Sessions => "Sessions & Input",
            Self::UpdatesSecurity => "Updates & Security",
        }
    }
}

/// Actions emitted by [`SettingsDialogState::show`] during one UI frame.
#[derive(Debug, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct SettingsDialogActions {
    /// Any setting changed and should be atomically persisted to `window_state.toml`.
    pub dirty: bool,
    /// User switched dark/light theme inside Settings.
    pub theme_changed_to_dark: Option<bool>,
    /// User changed global audio policy default (also apply immediately to active workspace).
    pub audio_policy_changed: Option<AudioPolicy>,
    /// User changed global clipboard policy default (also apply immediately to active workspace).
    pub clipboard_policy_changed: Option<ClipboardPolicy>,
    /// User changed update channel, startup check, or custom update folder.
    pub update_prefs_changed: bool,
    /// Open the Updates checker modal.
    pub open_updates: bool,
    /// Open the Pinned TLS Certificates manager.
    pub open_certs: bool,
    /// Open the Diagnostics & Connection Inspector.
    pub open_diagnostics: bool,
}

/// Interactive state for the Settings modal.
#[derive(Debug, Default)]
pub struct SettingsDialogState {
    /// Whether the modal is open.
    pub open: bool,
    /// Active left-hand category tab.
    pub section: SettingsSection,
    /// Editable custom update folder text buffer synced with `WindowPlacement`.
    pub custom_update_dir_input: String,
    /// Transient feedback notice (for example after copying config folder path).
    pub notice: Option<String>,
}

/// Read-only context displayed alongside editable settings.
#[derive(Debug, Clone)]
pub struct SettingsContext<'a> {
    /// Current `RDPTab` version.
    pub version: &'a str,
    /// Whether the current update dialog includes prereleases.
    pub include_prereleases: bool,
    /// Number of currently pinned TLS certificates.
    pub pinned_cert_count: usize,
    /// Per-user config directory path display.
    pub config_dir_display: Option<String>,
    /// Native owner HWND for OS folder picker.
    pub owner_hwnd: Option<isize>,
}

impl SettingsDialogState {
    /// Opens the Settings modal and syncs text buffers from `prefs`.
    pub fn open(&mut self, prefs: &WindowPlacement) {
        self.open = true;
        self.notice = None;
        self.custom_update_dir_input = prefs.custom_update_dir.clone().unwrap_or_default();
    }

    /// Renders the Settings modal when open.
    #[allow(clippy::too_many_lines)]
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        prefs: &mut WindowPlacement,
        sidebar_open: &mut bool,
        info: &SettingsContext<'_>,
        palette: UiPalette,
    ) -> SettingsDialogActions {
        let mut actions = SettingsDialogActions::default();
        if !self.open {
            return actions;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.open = false;
            return actions;
        }

        let mut keep_open = self.open;
        let mut close_clicked = false;
        egui::Window::new("Settings")
            .open(&mut keep_open)
            .collapsible(false)
            .resizable(false)
            .default_width(660.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                // Top category tabs
                ui.horizontal(|ui| {
                    for sec in SettingsSection::ALL {
                        let active = self.section == sec;
                        let btn = egui::Button::new(RichText::new(sec.label()).strong().color(
                            if active {
                                Color32::WHITE
                            } else {
                                palette.text_secondary
                            },
                        ))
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
                        .corner_radius(CornerRadius::same(7));
                        if ui.add(btn).clicked() {
                            self.section = sec;
                        }
                    }
                });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(8.0);

                match self.section {
                    SettingsSection::General => {
                        render_general_section(ui, prefs, palette, &mut actions);
                    }
                    SettingsSection::Appearance => {
                        render_appearance_section(ui, prefs, sidebar_open, palette, &mut actions);
                    }
                    SettingsSection::Sessions => {
                        render_sessions_section(ui, prefs, palette, &mut actions);
                    }
                    SettingsSection::UpdatesSecurity => {
                        self.render_updates_security_section(
                            ui,
                            prefs,
                            info,
                            palette,
                            &mut actions,
                        );
                    }
                }

                if let Some(note) = &self.notice {
                    ui.add_space(6.0);
                    ui.label(RichText::new(note).small().color(palette.success));
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Changes save automatically · Zero plaintext passwords")
                            .small()
                            .color(palette.text_muted),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(primary_button("Done", palette)).clicked() {
                            close_clicked = true;
                        }
                    });
                });
            });

        self.open = keep_open && !close_clicked;
        actions
    }

    #[allow(clippy::too_many_lines)]
    fn render_updates_security_section(
        &mut self,
        ui: &mut egui::Ui,
        prefs: &mut WindowPlacement,
        info: &SettingsContext<'_>,
        palette: UiPalette,
        actions: &mut SettingsDialogActions,
    ) {
        section_card(ui, "Updates", palette, |ui| {
            let mut prereleases = prefs
                .update_include_prereleases
                .unwrap_or(info.include_prereleases);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Release Channel:").color(palette.text_secondary));
                if ui
                    .selectable_label(!prereleases, "Stable Releases")
                    .clicked()
                    && prereleases
                {
                    prereleases = false;
                    prefs.update_include_prereleases = Some(false);
                    actions.dirty = true;
                    actions.update_prefs_changed = true;
                }
                if ui
                    .selectable_label(prereleases, "Include Pre-releases (RC)")
                    .clicked()
                    && !prereleases
                {
                    prereleases = true;
                    prefs.update_include_prereleases = Some(true);
                    actions.dirty = true;
                    actions.update_prefs_changed = true;
                }
            });

            ui.add_space(4.0);
            if ui
                .checkbox(
                    &mut prefs.auto_check_updates,
                    "Check for updates once automatically on startup (opt-in)",
                )
                .on_hover_text(
                    "Off by default — RDPTab makes zero background network requests unless you enable this.",
                )
                .changed()
            {
                actions.dirty = true;
                actions.update_prefs_changed = true;
            }

            ui.add_space(6.0);
            ui.label(
                RichText::new("Optional Local / SMB Custom Update Folder:")
                    .small()
                    .color(palette.text_secondary),
            );
            ui.horizontal(|ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.custom_update_dir_input)
                        .desired_width(340.0)
                        .hint_text(r"Leave blank for GitHub Releases (e.g. \\server\share\RDPTab)"),
                );
                if edit.changed() {
                    let trimmed = self.custom_update_dir_input.trim();
                    prefs.custom_update_dir = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                    actions.dirty = true;
                    actions.update_prefs_changed = true;
                }
                if native_folder_picker_available()
                    && ui.button("Browse…").clicked()
                    && let Some(dir) = pick_folder("Select Custom Update Folder", info.owner_hwnd)
                {
                    let display = dir.display().to_string();
                    self.custom_update_dir_input.clone_from(&display);
                    prefs.custom_update_dir = Some(display);
                    actions.dirty = true;
                    actions.update_prefs_changed = true;
                }
                if !self.custom_update_dir_input.is_empty() && ui.button("Clear").clicked() {
                    self.custom_update_dir_input.clear();
                    prefs.custom_update_dir = None;
                    actions.dirty = true;
                    actions.update_prefs_changed = true;
                }
            });

            ui.add_space(6.0);
            if ui.button("Check for Updates Now…").clicked() {
                actions.open_updates = true;
            }
        });

        ui.add_space(10.0);

        section_card(ui, "Security, Certificates & Config", palette, |ui| {
            ui.label(
                RichText::new(format!(
                    "RDPTab v{} · Zero telemetry · Zero plaintext passwords on disk",
                    info.version
                ))
                .small()
                .color(palette.text_secondary),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui
                    .button(format!(
                        "Manage Pinned TLS Certificates ({})…",
                        info.pinned_cert_count
                    ))
                    .clicked()
                {
                    actions.open_certs = true;
                }
                if ui.button("Open Diagnostics & Inspector…").clicked() {
                    actions.open_diagnostics = true;
                }
            });
            if let Some(dir) = &info.config_dir_display {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Config Folder:")
                            .small()
                            .color(palette.text_secondary),
                    );
                    ui.label(
                        RichText::new(dir)
                            .monospace()
                            .small()
                            .color(palette.text_muted),
                    );
                    if ui.small_button("Copy").clicked() {
                        ui.ctx().copy_text(dir.clone());
                        self.notice = Some("Copied config directory path.".to_owned());
                    }
                });
            }
        });
    }
}

fn render_general_section(
    ui: &mut egui::Ui,
    prefs: &mut WindowPlacement,
    palette: UiPalette,
    actions: &mut SettingsDialogActions,
) {
    section_card(ui, "Startup & Session Restore", palette, |ui| {
        if ui
            .checkbox(
                &mut prefs.restore_sessions_on_startup,
                "Reopen previously open RDP sessions when RDPTab starts",
            )
            .changed()
        {
            actions.dirty = true;
        }
        ui.indent("restore_auto_indent", |ui| {
            ui.add_enabled_ui(prefs.restore_sessions_on_startup, |ui| {
                if ui
                    .checkbox(
                        &mut prefs.restore_auto_connect,
                        "Auto-connect restored tabs when saved credentials are available",
                    )
                    .on_hover_text(
                        "Tabs without saved credentials reopen cleanly ready for 1-click sign-in instead of spamming overlapping password modals.",
                    )
                    .changed()
                {
                    actions.dirty = true;
                }
            });
        });

        ui.add_space(4.0);
        if ui
            .checkbox(
                &mut prefs.confirm_close_live_tabs,
                "Ask before closing RDPTab while live RDP sessions are active",
            )
            .changed()
        {
            actions.dirty = true;
        }
    });

    ui.add_space(10.0);

    section_card(ui, "Connection Defaults & History", palette, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Default Quick Connect Scale Mode:").color(palette.text_secondary),
            );
            for (label, mode) in [
                ("Fit & Resize", ScaleMode::FitResize),
                ("Smart Scale", ScaleMode::SmartScale),
                ("1:1 Pixels", ScaleMode::OneToOne),
            ] {
                if ui
                    .selectable_label(prefs.default_scale_mode == mode, label)
                    .clicked()
                    && prefs.default_scale_mode != mode
                {
                    prefs.default_scale_mode = mode;
                    actions.dirty = true;
                }
            }
        });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Auto-Reconnect Attempts:").color(palette.text_secondary));
            for (label, count) in [("Off", 0u32), ("3 (Default)", 3), ("5", 5), ("10", 10)] {
                if ui
                    .selectable_label(prefs.auto_reconnect_attempts == count, label)
                    .clicked()
                    && prefs.auto_reconnect_attempts != count
                {
                    prefs.auto_reconnect_attempts = count;
                    actions.dirty = true;
                }
            }
        });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let count = prefs.recent_quick_connects.len();
            ui.label(
                RichText::new(format!("Quick Connect History: {count} saved target(s)"))
                    .small()
                    .color(palette.text_secondary),
            );
            if count > 0 && ui.small_button("Clear History").clicked() {
                prefs.recent_quick_connects.clear();
                actions.dirty = true;
            }
        });
    });
}

fn render_appearance_section(
    ui: &mut egui::Ui,
    prefs: &mut WindowPlacement,
    sidebar_open: &mut bool,
    palette: UiPalette,
    actions: &mut SettingsDialogActions,
) {
    section_card(ui, "Theme & Window Chrome", palette, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Color Theme:").color(palette.text_secondary));
            if ui
                .selectable_label(prefs.dark_mode, "Obsidian Dark (Default)")
                .clicked()
                && !prefs.dark_mode
            {
                prefs.dark_mode = true;
                actions.dirty = true;
                actions.theme_changed_to_dark = Some(true);
            }
            if ui
                .selectable_label(!prefs.dark_mode, "Slate Light")
                .clicked()
                && prefs.dark_mode
            {
                prefs.dark_mode = false;
                actions.dirty = true;
                actions.theme_changed_to_dark = Some(false);
            }
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Synchronizes natively with Windows 11 Dark/Light titlebar tint and Mica backdrop.",
            )
            .small()
            .color(palette.text_muted),
        );
    });

    ui.add_space(10.0);

    section_card(ui, "Sidebar Layout", palette, |ui| {
        if ui
            .checkbox(sidebar_open, "Show Connections & Credentials sidebar")
            .changed()
        {
            prefs.sidebar_open = *sidebar_open;
            actions.dirty = true;
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let cur_w = prefs.sidebar_width.unwrap_or(DEFAULT_SIDEBAR_WIDTH);
            ui.label(
                RichText::new(format!("Saved Sidebar Width: {cur_w} pt"))
                    .small()
                    .color(palette.text_secondary),
            );
            if prefs.sidebar_width.is_some() && ui.small_button("Reset to Default").clicked() {
                prefs.sidebar_width = None;
                actions.dirty = true;
            }
        });
    });
}

fn render_sessions_section(
    ui: &mut egui::Ui,
    prefs: &mut WindowPlacement,
    palette: UiPalette,
    actions: &mut SettingsDialogActions,
) {
    section_card(
        ui,
        "Multi-Tab Audio & Clipboard Arbitration",
        palette,
        |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Audio Policy:").color(palette.text_secondary));
                for policy in [
                    AudioPolicy::ActiveTabOnly,
                    AudioPolicy::AllUnmutedTabs,
                    AudioPolicy::Muted,
                ] {
                    if ui
                        .selectable_label(prefs.default_audio_policy == policy, policy.label())
                        .clicked()
                        && prefs.default_audio_policy != policy
                    {
                        prefs.default_audio_policy = policy;
                        actions.dirty = true;
                        actions.audio_policy_changed = Some(policy);
                    }
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Clipboard Policy:").color(palette.text_secondary));
                for policy in [ClipboardPolicy::ActiveTabOnly, ClipboardPolicy::Disabled] {
                    if ui
                        .selectable_label(prefs.default_clipboard_policy == policy, policy.label())
                        .clicked()
                        && prefs.default_clipboard_policy != policy
                    {
                        prefs.default_clipboard_policy = policy;
                        actions.dirty = true;
                        actions.clipboard_policy_changed = Some(policy);
                    }
                }
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Inactive tabs never touch the OS clipboard or leak data between remote hosts.",
                )
                .small()
                .color(palette.text_muted),
            );
        },
    );

    ui.add_space(10.0);

    section_card(ui, "Keyboard Grab & Escape Chords", palette, |ui| {
        if ui
            .checkbox(
                &mut prefs.auto_grab_in_fullscreen,
                "Automatically grab Windows system keys (Win, Alt+Tab) when entering fullscreen",
            )
            .changed()
        {
            actions.dirty = true;
        }
        ui.add_space(6.0);
        let hook_status = if KeyboardGrabHook::is_supported() {
            "Active Windows low-level hook (WH_KEYBOARD_LL) captures Win, Win+R/E/D, Alt+Tab, Alt+Space, and PrintScreen only while focused and grabbed."
        } else {
            "OS-level system key hook is Windows-only; local chord routing remains active."
        };
        ui.label(RichText::new(hook_status).small().color(palette.text_muted));
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Always-reachable escape chords: Ctrl+Alt+Home (ungrab) · Ctrl+Alt+←/→ (switch tabs) · Ctrl+Alt+G (Tab Wall) · Ctrl+Alt+Enter (fullscreen)",
            )
            .small()
            .monospace()
            .color(palette.accent_glow),
        );
    });
}

fn section_card(
    ui: &mut egui::Ui,
    title: &str,
    palette: UiPalette,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    egui::Frame::new()
        .fill(palette.chrome_bg)
        .stroke(Stroke::new(1.0, palette.border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(title).strong().color(palette.text_primary));
            ui.add_space(6.0);
            add_contents(ui);
        });
}
