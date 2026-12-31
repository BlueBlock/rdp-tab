//! OpenChamber/PiChamber-style desktop update manager & modal for `RDPTab`.
//!
//! - **Zero automatic background phone-home by default:** only contacts GitHub Releases when
//!   the user clicks **Updates** or explicitly opts in to startup update checks.
//! - **Two-stage Download -> Restart to Update:** downloads the `.msi` in the background with
//!   a live progress bar and `SHA-256` verification without interrupting open RDP tabs, then
//!   presents a one-click **Restart to Update** button.
//! - **Optional Local / SMB Update Share:** supports an opt-in user-configured folder
//!   (`RDPTAB_UPDATE_DIR` or Settings) containing `version.txt` + `.msi`, matching
//!   OpenChamber/PiChamber's custom share updater workflow without hardcoding any LAN paths.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread;

use egui::{Align2, CornerRadius, Margin, RichText, Stroke, TextureHandle, Vec2};
use rdptab_core::{
    DEFAULT_RELEASES_PAGE_URL, UpdateCheckResult, UpdateStatusKind, should_include_prereleases,
};
use rdptab_platform::{
    StagedUpdate, UpdateDownloadProgress, check_for_updates_with_source, launch_staged_update,
    native_folder_picker_available, open_release_url, pick_folder, resolve_effective_update_dir,
    stage_update,
};

use crate::ui_theme::{UiPalette, badge_frame, primary_button, success_button};

/// Outcome returned each frame by [`UpdateDialogState::show`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateDialogOutcome {
    /// Continue normal execution.
    Continue,
    /// Verified Windows MSI installer was launched; GUI should shut down cleanly so files unlock.
    ExitForInstall,
}

/// Top-bar update pill state derived from [`UpdateDialogState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateTopBarBadge {
    /// Idle (no known pending update).
    Idle,
    /// Actively checking GitHub Releases or local share.
    Checking,
    /// Newer release discovered; user can open modal to review notes and download.
    Available(String),
    /// Downloading/verifying payload in the background (`Some(0..=100)` when total size known).
    Downloading(Option<u8>),
    /// Verified installer is staged on disk and ready for one-click restart.
    ReadyToRestart(String),
}

enum UpdateWorkerMsg {
    Checked(Box<UpdateCheckResult>),
    Progress(UpdateDownloadProgress),
    Staged(Result<Box<StagedUpdate>, String>),
}

/// Persistent desktop update manager & modal state owned by `RdpTabApp`.
#[allow(clippy::struct_excessive_bools)]
pub struct UpdateDialogState {
    /// Whether the Updates modal is currently visible.
    pub open: bool,
    /// Persisted pre-release (RC) channel toggle.
    pub include_prereleases: bool,
    /// Persisted opt-in startup check toggle (`false` by default — zero background phone-home).
    pub auto_check_updates: bool,
    /// Optional user-configured local or UNC/SMB folder path.
    pub custom_update_dir: String,
    /// Set to `true` whenever the user changes persisted update preferences.
    pub prefs_dirty: bool,
    current_version: &'static str,
    checking: bool,
    downloading: bool,
    progress: Option<UpdateDownloadProgress>,
    last_check: Option<UpdateCheckResult>,
    staged: Option<StagedUpdate>,
    status_notice: Option<String>,
    error_banner: Option<String>,
    show_options: bool,
    rx: Option<Receiver<UpdateWorkerMsg>>,
    wake_ui: Arc<dyn Fn() + Send + Sync>,
}

impl std::fmt::Debug for UpdateDialogState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateDialogState")
            .field("open", &self.open)
            .field("current_version", &self.current_version)
            .field("include_prereleases", &self.include_prereleases)
            .field("auto_check_updates", &self.auto_check_updates)
            .field("checking", &self.checking)
            .field("downloading", &self.downloading)
            .field("staged", &self.staged.is_some())
            .finish_non_exhaustive()
    }
}

impl UpdateDialogState {
    /// Creates the persistent update manager from saved preferences.
    ///
    /// Never performs any network request unless `auto_check_updates` was explicitly opted into
    /// by the user or [`Self::open_modal`] / [`Self::start_check`] is invoked.
    pub fn new(
        current_version: &'static str,
        saved_prereleases: Option<bool>,
        auto_check_updates: bool,
        custom_update_dir: Option<String>,
        wake_ui: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let include_prereleases =
            saved_prereleases.unwrap_or_else(|| should_include_prereleases(current_version, false));
        let mut mgr = Self {
            open: false,
            include_prereleases,
            auto_check_updates,
            custom_update_dir: custom_update_dir.unwrap_or_default(),
            prefs_dirty: false,
            current_version,
            checking: false,
            downloading: false,
            progress: None,
            last_check: None,
            staged: None,
            status_notice: None,
            error_banner: None,
            show_options: false,
            rx: None,
            wake_ui,
        };
        if auto_check_updates {
            mgr.start_check();
        }
        mgr
    }

    /// Opens the Updates modal, kicking off a fresh check if idle and not already staged.
    pub fn open_modal(&mut self) {
        self.open = true;
        if !self.checking && !self.downloading && self.staged.is_none() {
            self.start_check();
        }
    }

    /// Returns the live status pill shown in the top bar even when the modal is closed.
    pub fn top_bar_badge(&self) -> UpdateTopBarBadge {
        if let Some(staged) = &self.staged {
            return UpdateTopBarBadge::ReadyToRestart(staged.target_version.clone());
        }
        if self.downloading {
            let pct = self
                .progress
                .and_then(UpdateDownloadProgress::fraction)
                .map(fraction_to_percent);
            return UpdateTopBarBadge::Downloading(pct);
        }
        if self.checking {
            return UpdateTopBarBadge::Checking;
        }
        if let Some(res) = &self.last_check
            && res.status == UpdateStatusKind::UpdateAvailable
            && let Some(ver) = &res.latest_version
        {
            return UpdateTopBarBadge::Available(ver.clone());
        }
        UpdateTopBarBadge::Idle
    }

    /// Synchronizes update preferences edited in the main Settings modal.
    pub fn sync_prefs(
        &mut self,
        include_prereleases: Option<bool>,
        auto_check_updates: bool,
        custom_update_dir: Option<&str>,
    ) {
        if let Some(pre) = include_prereleases {
            self.include_prereleases = pre;
        }
        self.auto_check_updates = auto_check_updates;
        custom_update_dir
            .unwrap_or_default()
            .clone_into(&mut self.custom_update_dir);
    }

    /// Returns the trimmed custom update folder preference suitable for persistence.
    pub fn persisted_custom_update_dir(&self) -> Option<String> {
        let trimmed = self.custom_update_dir.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    /// Polls any in-flight worker messages (must be called every frame, even when closed).
    pub fn poll_background(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.rx {
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    UpdateWorkerMsg::Checked(res) => {
                        self.checking = false;
                        // Preserve already-staged installer if it still matches this release.
                        let keep_staged = self.staged.as_ref().is_some_and(|st| {
                            res.update_available
                                && res.latest_version.as_deref() == Some(st.target_version.as_str())
                                && st.msi_path.is_file()
                        });
                        if !keep_staged {
                            self.staged = None;
                        }
                        self.last_check = Some(*res);
                    }
                    UpdateWorkerMsg::Progress(prog) => {
                        self.progress = Some(prog);
                    }
                    UpdateWorkerMsg::Staged(Ok(staged)) => {
                        self.downloading = false;
                        self.progress = None;
                        self.error_banner = None;
                        let short_sha = &staged.sha256[..12.min(staged.sha256.len())];
                        self.status_notice = Some(format!(
                            "Verified SHA-256 ({short_sha}) and staged {}. Ready to restart and install.",
                            staged.asset_name
                        ));
                        self.staged = Some(*staged);
                    }
                    UpdateWorkerMsg::Staged(Err(err)) => {
                        self.downloading = false;
                        self.progress = None;
                        self.status_notice = None;
                        self.error_banner = Some(err);
                    }
                }
            }
        }
        if self.checking || self.downloading {
            ctx.request_repaint_after(std::time::Duration::from_millis(90));
        }
    }

    /// Begins a background check against the configured source (Local/SMB share or GitHub Releases).
    pub fn start_check(&mut self) {
        if self.checking || self.downloading {
            return;
        }
        self.checking = true;
        self.error_banner = None;
        self.status_notice = None;
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let ver = self.current_version;
        let pre = self.include_prereleases;
        let share_dir = resolve_effective_update_dir(self.persisted_custom_update_dir().as_deref());
        let wake = Arc::clone(&self.wake_ui);
        thread::Builder::new()
            .name("rdptab-update-check".to_owned())
            .spawn(move || {
                let res = check_for_updates_with_source(ver, pre, share_dir.as_deref());
                let _ = tx.send(UpdateWorkerMsg::Checked(Box::new(res)));
                wake();
            })
            .ok();
        (self.wake_ui)();
    }

    fn start_download(&mut self) {
        if self.checking || self.downloading {
            return;
        }
        let Some(check) = self.last_check.clone() else {
            return;
        };
        self.downloading = true;
        self.error_banner = None;
        self.status_notice = None;
        self.progress = Some(UpdateDownloadProgress {
            downloaded_bytes: 0,
            total_bytes: None,
            stage: "Preparing",
        });

        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let wake = Arc::clone(&self.wake_ui);
        thread::Builder::new()
            .name("rdptab-update-download".to_owned())
            .spawn(move || {
                let tx_prog = tx.clone();
                let wake_prog = Arc::clone(&wake);
                let result = stage_update(&check, move |p| {
                    let _ = tx_prog.send(UpdateWorkerMsg::Progress(p));
                    wake_prog();
                })
                .map(Box::new);
                let _ = tx.send(UpdateWorkerMsg::Staged(result));
                wake();
            })
            .ok();
        (self.wake_ui)();
    }

    fn trigger_restart_install(&mut self) -> UpdateDialogOutcome {
        let Some(staged) = &self.staged else {
            return UpdateDialogOutcome::Continue;
        };
        match launch_staged_update(staged, true) {
            Ok(res) if res.launched => {
                self.status_notice = Some(res.message);
                UpdateDialogOutcome::ExitForInstall
            }
            Ok(res) => {
                self.status_notice = Some(res.message);
                UpdateDialogOutcome::Continue
            }
            Err(err) => {
                self.error_banner = Some(err);
                self.staged = None;
                UpdateDialogOutcome::Continue
            }
        }
    }

    /// Renders the OpenChamber/PiChamber-style Updates modal when [`Self::open`] is `true`.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        owner_hwnd: Option<isize>,
        palette: UiPalette,
        brand_icon: Option<&TextureHandle>,
    ) -> UpdateDialogOutcome {
        if !self.open {
            return UpdateDialogOutcome::Continue;
        }

        let escape_pressed = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut close_clicked = false;
        let mut refresh_clicked = false;
        let mut download_clicked = false;
        let mut restart_clicked = false;
        let mut open_url: Option<String> = None;

        egui::Window::new("RDPTab Updates")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(560.0, 0.0))
            .show(ctx, |ui| {
                self.render_header(ui, palette, brand_icon);
                ui.add_space(10.0);
                self.render_body(ui, palette, &mut open_url);
                self.render_progress_and_alerts(ui, palette);
                ui.add_space(8.0);
                self.render_options_drawer(ui, owner_hwnd, palette, &mut refresh_clicked);
                ui.add_space(10.0);
                ui.separator();
                ui.add_space(8.0);
                self.render_footer(
                    ui,
                    palette,
                    &mut refresh_clicked,
                    &mut download_clicked,
                    &mut restart_clicked,
                    &mut open_url,
                    &mut close_clicked,
                );
            });

        if let Some(url) = open_url
            && let Err(err) = open_release_url(&url)
        {
            self.error_banner = Some(err);
        }
        if restart_clicked {
            return self.trigger_restart_install();
        }
        if refresh_clicked {
            self.start_check();
        } else if download_clicked {
            self.start_download();
        } else if close_clicked || escape_pressed {
            self.open = false;
        }

        UpdateDialogOutcome::Continue
    }

    fn render_header(
        &self,
        ui: &mut egui::Ui,
        palette: UiPalette,
        brand_icon: Option<&TextureHandle>,
    ) {
        let heading_text = if self.staged.is_some() {
            "Update ready to install"
        } else if self.downloading {
            "Downloading update…"
        } else if self.checking {
            "Checking for updates…"
        } else {
            match self.last_check.as_ref().map(|c| c.status) {
                Some(UpdateStatusKind::UpdateAvailable) => "Update available",
                Some(UpdateStatusKind::UpToDate) => "RDPTab is up to date",
                Some(UpdateStatusKind::Error) => "Update check failed",
                None => "Check for updates",
            }
        };

        ui.horizontal(|ui| {
            if let Some(tex) = brand_icon {
                ui.image((tex.id(), Vec2::splat(30.0)));
                ui.add_space(4.0);
            }
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(heading_text)
                        .size(17.0)
                        .strong()
                        .color(palette.text_primary),
                );
                ui.horizontal_wrapped(|ui| {
                    let cur_label = self
                        .last_check
                        .as_ref()
                        .map_or(self.current_version, |c| c.current_version.as_str());
                    ui.label(
                        RichText::new(format!("v{cur_label}"))
                            .monospace()
                            .small()
                            .color(palette.text_secondary),
                    );
                    if let Some(res) = &self.last_check
                        && res.update_available
                        && let Some(next_ver) = &res.latest_version
                    {
                        ui.label(RichText::new("->").small().color(palette.text_muted));
                        ui.label(
                            RichText::new(format!("v{next_ver}"))
                                .monospace()
                                .small()
                                .strong()
                                .color(palette.accent_glow),
                        );
                    }

                    let channel_label = if self.include_prereleases {
                        "RC channel"
                    } else {
                        "Stable"
                    };
                    badge_frame(palette.accent_soft_bg, palette.border_strong).show(ui, |ui| {
                        ui.label(
                            RichText::new(channel_label)
                                .small()
                                .color(palette.accent_glow),
                        );
                    });

                    let source = self
                        .last_check
                        .as_ref()
                        .and_then(|c| c.source_label.as_deref())
                        .unwrap_or_else(|| {
                            if resolve_effective_update_dir(
                                self.persisted_custom_update_dir().as_deref(),
                            )
                            .is_some()
                            {
                                "Local / SMB Share"
                            } else {
                                "GitHub Releases"
                            }
                        });
                    badge_frame(palette.card_bg, palette.border_subtle).show(ui, |ui| {
                        ui.label(RichText::new(source).small().color(palette.text_secondary));
                    });
                });
            });
        });
    }

    fn render_body(&self, ui: &mut egui::Ui, palette: UiPalette, open_url: &mut Option<String>) {
        egui::Frame::new()
            .fill(palette.card_bg)
            .stroke(Stroke::new(1.0, palette.border_subtle))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                if self.checking {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new("Contacting update source…")
                                .color(palette.text_secondary),
                        );
                    });
                    return;
                }

                let Some(res) = &self.last_check else {
                    ui.label(
                        RichText::new("Click Check Again to query for new releases.")
                            .color(palette.text_secondary),
                    );
                    return;
                };

                match res.status {
                    UpdateStatusKind::UpToDate => {
                        let latest = res
                            .latest_version
                            .as_deref()
                            .unwrap_or(self.current_version);
                        ui.horizontal(|ui| {
                            badge_frame(palette.success_bg, palette.success).show(ui, |ui| {
                                ui.label(
                                    RichText::new("Current")
                                        .small()
                                        .strong()
                                        .color(palette.success),
                                );
                            });
                            ui.label(
                                RichText::new(format!(
                                    "You are running the latest build (v{latest})."
                                ))
                                .color(palette.text_primary),
                            );
                        });
                        if let Some(notes) = res.release_notes.as_deref() {
                            ui.add_space(8.0);
                            render_release_notes_scroll(ui, notes, palette);
                        }
                    }
                    UpdateStatusKind::UpdateAvailable => {
                        if let Some(published) = res.published_at.as_deref() {
                            let short_date = published.split('T').next().unwrap_or(published);
                            ui.label(
                                RichText::new(format!("Published {short_date}"))
                                    .small()
                                    .color(palette.text_muted),
                            );
                            ui.add_space(4.0);
                        }
                        if let Some(notes) = res
                            .release_notes
                            .as_deref()
                            .or(res.notes_summary.as_deref())
                        {
                            render_release_notes_scroll(ui, notes, palette);
                        } else {
                            ui.label(
                                RichText::new("A newer release of RDPTab is ready to download.")
                                    .color(palette.text_secondary),
                            );
                        }
                        if !res.self_update_supported {
                            ui.add_space(8.0);
                            if let Some(reason) = &res.self_update_disabled_reason {
                                ui.label(RichText::new(reason).small().color(palette.text_muted));
                            }
                            if let Some(url) = &res.release_url
                                && ui.button("Open Release Download Page").clicked()
                            {
                                *open_url = Some(url.clone());
                            }
                        }
                    }
                    UpdateStatusKind::Error => {
                        let err = res
                            .error
                            .as_deref()
                            .unwrap_or("Unable to reach update source.");
                        ui.label(RichText::new(err).color(palette.danger));
                    }
                }
            });
    }

    fn render_progress_and_alerts(&self, ui: &mut egui::Ui, palette: UiPalette) {
        if self.downloading {
            ui.add_space(10.0);
            let prog = self.progress.unwrap_or(UpdateDownloadProgress {
                downloaded_bytes: 0,
                total_bytes: None,
                stage: "Downloading",
            });
            ui.horizontal(|ui| {
                ui.spinner();
                let left = match prog.total_bytes {
                    Some(total) if total > 0 => format!(
                        "{} update payload… {} / {}",
                        prog.stage,
                        format_mb(prog.downloaded_bytes),
                        format_mb(total)
                    ),
                    _ => format!(
                        "{} update payload… {}",
                        prog.stage,
                        format_mb(prog.downloaded_bytes)
                    ),
                };
                ui.label(RichText::new(left).small().color(palette.text_secondary));
                if let Some(frac) = prog.fraction() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{}%", fraction_to_percent(frac)))
                                .monospace()
                                .small()
                                .strong()
                                .color(palette.accent_glow),
                        );
                    });
                }
            });
            ui.add_space(4.0);
            let bar = match prog.fraction() {
                Some(frac) => egui::ProgressBar::new(frac)
                    .fill(palette.accent)
                    .desired_height(7.0)
                    .corner_radius(CornerRadius::same(4)),
                None => egui::ProgressBar::new(0.25)
                    .animate(true)
                    .fill(palette.accent)
                    .desired_height(7.0)
                    .corner_radius(CornerRadius::same(4)),
            };
            ui.add(bar);
        }

        if let Some(msg) = &self.status_notice {
            ui.add_space(8.0);
            egui::Frame::new()
                .fill(palette.success_bg)
                .stroke(Stroke::new(1.0, palette.success))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(RichText::new(msg).small().color(palette.text_primary));
                });
        }

        if let Some(err) = &self.error_banner {
            ui.add_space(8.0);
            egui::Frame::new()
                .fill(palette.danger_bg)
                .stroke(Stroke::new(1.0, palette.danger))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(RichText::new(err).small().color(palette.danger));
                });
        }
    }

    #[allow(clippy::too_many_lines)]
    fn render_options_drawer(
        &mut self,
        ui: &mut egui::Ui,
        owner_hwnd: Option<isize>,
        palette: UiPalette,
        refresh_clicked: &mut bool,
    ) {
        let toggle_label = if self.show_options {
            "v Update Channel & Source Options"
        } else {
            "> Update Channel & Source Options"
        };
        if ui
            .add(
                egui::Button::new(
                    RichText::new(toggle_label)
                        .small()
                        .color(palette.text_secondary),
                )
                .frame(false),
            )
            .clicked()
        {
            self.show_options = !self.show_options;
        }
        if !self.show_options {
            return;
        }

        egui::Frame::new()
            .fill(palette.input_bg)
            .stroke(Stroke::new(1.0, palette.border_subtle))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                let busy = self.checking || self.downloading;

                ui.horizontal(|ui| {
                    ui.label(RichText::new("Channel:").small().color(palette.text_secondary));
                    let prev = self.include_prereleases;
                    ui.add_enabled(
                        !busy,
                        egui::RadioButton::new(!self.include_prereleases, "Stable"),
                    )
                    .clicked()
                    .then(|| self.include_prereleases = false);
                    ui.add_enabled(
                        !busy,
                        egui::RadioButton::new(self.include_prereleases, "Pre-release (RC)"),
                    )
                    .clicked()
                    .then(|| self.include_prereleases = true);
                    if self.include_prereleases != prev {
                        self.prefs_dirty = true;
                        self.staged = None;
                        *refresh_clicked = true;
                    }
                });

                let prev_auto = self.auto_check_updates;
                ui.checkbox(
                    &mut self.auto_check_updates,
                    "Check for updates on startup (opt-in; off by default for zero background traffic)",
                );
                if self.auto_check_updates != prev_auto {
                    self.prefs_dirty = true;
                }

                ui.add_space(4.0);
                ui.label(
                    RichText::new("Optional Local / SMB Update Folder (version.txt + .msi):")
                        .small()
                        .color(palette.text_secondary),
                );
                ui.horizontal(|ui| {
                    let prev_dir = self.custom_update_dir.clone();
                    let resp = ui.add_enabled(
                        !busy,
                        egui::TextEdit::singleline(&mut self.custom_update_dir)
                            .desired_width(355.0)
                            .hint_text("Leave blank to use GitHub Releases"),
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        *refresh_clicked = true;
                    }
                    if native_folder_picker_available()
                        && ui
                            .add_enabled(!busy, egui::Button::new("Browse…").small())
                            .clicked()
                        && let Some(dir) =
                            pick_folder("Select Local / SMB Update Folder", owner_hwnd)
                    {
                        self.custom_update_dir = dir.display().to_string();
                        self.prefs_dirty = true;
                        self.staged = None;
                        *refresh_clicked = true;
                    }
                    if !self.custom_update_dir.trim().is_empty()
                        && ui
                            .add_enabled(!busy, egui::Button::new("Clear").small())
                            .clicked()
                    {
                        self.custom_update_dir.clear();
                        self.prefs_dirty = true;
                        self.staged = None;
                        *refresh_clicked = true;
                    }
                    if self.custom_update_dir != prev_dir {
                        self.prefs_dirty = true;
                        self.staged = None;
                    }
                });
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_footer(
        &self,
        ui: &mut egui::Ui,
        palette: UiPalette,
        refresh_clicked: &mut bool,
        download_clicked: &mut bool,
        restart_clicked: &mut bool,
        open_url: &mut Option<String>,
        close_clicked: &mut bool,
    ) {
        let busy = self.checking || self.downloading;
        ui.horizontal(|ui| {
            if ui
                .button("GitHub Releases")
                .on_hover_text("Open GitHub Releases page in your browser")
                .clicked()
            {
                *open_url = Some(
                    self.last_check
                        .as_ref()
                        .and_then(|c| c.release_url.clone())
                        .unwrap_or_else(|| DEFAULT_RELEASES_PAGE_URL.to_owned()),
                );
            }
            if ui
                .add_enabled(!busy, egui::Button::new("Check Again"))
                .clicked()
            {
                *refresh_clicked = true;
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.staged.is_some() {
                    if ui
                        .add(success_button("Restart to Update", palette))
                        .on_hover_text(
                            "Close active tabs, install the SHA-256 verified MSI, and relaunch RDPTab",
                        )
                        .clicked()
                    {
                        *restart_clicked = true;
                    }
                } else if self.downloading {
                    if ui
                        .button("Continue in Background")
                        .on_hover_text("Keep downloading while you work; the top bar will show progress")
                        .clicked()
                    {
                        *close_clicked = true;
                    }
                } else if let Some(res) = &self.last_check
                    && res.status == UpdateStatusKind::UpdateAvailable
                    && res.self_update_supported
                    && ui
                        .add(primary_button("Download Update", palette))
                        .on_hover_text("Download and verify SHA-256 without interrupting open RDP tabs")
                        .clicked()
                {
                    *download_clicked = true;
                }

                if !self.downloading && ui.button("Close").clicked() {
                    *close_clicked = true;
                }
            });
        });
    }
}

fn render_release_notes_scroll(ui: &mut egui::Ui, notes: &str, palette: UiPalette) {
    egui::ScrollArea::vertical()
        .id_salt("update_release_notes_scroll")
        .max_height(220.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            for raw_line in notes.lines() {
                let line = raw_line.trim();
                if line.is_empty() {
                    ui.add_space(4.0);
                } else if let Some(heading) = line
                    .strip_prefix("### ")
                    .or_else(|| line.strip_prefix("## "))
                    .or_else(|| line.strip_prefix("# "))
                {
                    ui.add_space(3.0);
                    ui.label(
                        RichText::new(heading.trim())
                            .strong()
                            .color(palette.accent_glow),
                    );
                } else if let Some(bullet) =
                    line.strip_prefix("- ").or_else(|| line.strip_prefix("* "))
                {
                    ui.horizontal_wrapped(|ui| {
                        ui.add_space(6.0);
                        ui.label(RichText::new("•").color(palette.accent_glow));
                        ui.label(
                            RichText::new(bullet.trim())
                                .small()
                                .color(palette.text_primary),
                        );
                    });
                } else {
                    ui.label(RichText::new(line).small().color(palette.text_secondary));
                }
            }
        });
}

#[allow(clippy::cast_precision_loss)]
fn format_mb(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn fraction_to_percent(frac: f32) -> u8 {
    (frac.clamp(0.0, 1.0) * 100.0).round() as u8
}
