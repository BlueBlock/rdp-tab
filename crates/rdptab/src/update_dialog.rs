//! On-demand "Check for Updates" modal dialog (zero automatic background phone-home).
//!
//! Only contacts GitHub Releases when explicitly opened or refreshed by the user.
//! On Windows, supports opt-in SHA-256 verified MSI upgrade via `msiexec.exe`.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread;

use egui::{Align2, Color32, CornerRadius, Margin, RichText, Stroke, Vec2};
use rdptab_core::{
    DEFAULT_RELEASES_PAGE_URL, InstallUpdateResult, UpdateCheckResult, UpdateStatusKind,
    should_include_prereleases,
};
use rdptab_platform::{check_for_updates, install_update, open_release_url};

/// Outcome returned each frame by [`UpdateDialogState::show`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateDialogOutcome {
    /// Dialog stays open.
    Open,
    /// User closed the dialog.
    Closed,
    /// Verified Windows MSI installer was launched; GUI should shut down cleanly so files unlock.
    ExitForInstall,
}

enum UpdateWorkerMsg {
    Checked(Box<UpdateCheckResult>),
    Installed(Result<InstallUpdateResult, String>),
}

/// Interactive state for the on-demand Updates modal.
pub struct UpdateDialogState {
    current_version: &'static str,
    include_prereleases: bool,
    checking: bool,
    installing: bool,
    last_check: Option<UpdateCheckResult>,
    install_status: Option<String>,
    install_error: Option<String>,
    rx: Option<Receiver<UpdateWorkerMsg>>,
    wake_ui: Arc<dyn Fn() + Send + Sync>,
}

impl std::fmt::Debug for UpdateDialogState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateDialogState")
            .field("current_version", &self.current_version)
            .field("include_prereleases", &self.include_prereleases)
            .field("checking", &self.checking)
            .field("installing", &self.installing)
            .finish_non_exhaustive()
    }
}

impl UpdateDialogState {
    /// Opens the dialog and immediately begins an explicit user-initiated check.
    pub fn open_and_check(
        current_version: &'static str,
        wake_ui: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let include_prereleases = should_include_prereleases(current_version, false);
        let mut dlg = Self {
            current_version,
            include_prereleases,
            checking: false,
            installing: false,
            last_check: None,
            install_status: None,
            install_error: None,
            rx: None,
            wake_ui,
        };
        dlg.start_check();
        dlg
    }

    fn start_check(&mut self) {
        if self.checking || self.installing {
            return;
        }
        self.checking = true;
        self.install_error = None;
        self.install_status = None;
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let ver = self.current_version;
        let pre = self.include_prereleases;
        let wake = Arc::clone(&self.wake_ui);
        thread::Builder::new()
            .name("rdptab-update-check".to_owned())
            .spawn(move || {
                let res = check_for_updates(ver, pre);
                let _ = tx.send(UpdateWorkerMsg::Checked(Box::new(res)));
                wake();
            })
            .ok();
        (self.wake_ui)();
    }

    fn start_install(&mut self) {
        if self.checking || self.installing {
            return;
        }
        self.installing = true;
        self.install_error = None;
        self.install_status = Some("Downloading MSI and verifying SHA-256 checksum…".to_owned());
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let ver = self.current_version;
        let pre = self.include_prereleases;
        let wake = Arc::clone(&self.wake_ui);
        thread::Builder::new()
            .name("rdptab-update-install".to_owned())
            .spawn(move || {
                let res = install_update(ver, pre, false, true);
                let _ = tx.send(UpdateWorkerMsg::Installed(res));
                wake();
            })
            .ok();
        (self.wake_ui)();
    }

    fn poll_worker(&mut self) -> bool {
        let mut launch_exit = false;
        if let Some(rx) = &self.rx {
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    UpdateWorkerMsg::Checked(res) => {
                        self.checking = false;
                        self.last_check = Some(*res);
                    }
                    UpdateWorkerMsg::Installed(Ok(res)) => {
                        self.installing = false;
                        self.install_status = Some(res.message);
                        if res.launched {
                            launch_exit = true;
                        }
                    }
                    UpdateWorkerMsg::Installed(Err(err)) => {
                        self.installing = false;
                        self.install_status = None;
                        self.install_error = Some(err);
                    }
                }
            }
        }
        launch_exit
    }

    /// Polls any background worker message and renders the modal window.
    pub fn show(&mut self, ctx: &egui::Context) -> UpdateDialogOutcome {
        if self.poll_worker() {
            return UpdateDialogOutcome::ExitForInstall;
        }
        if self.checking || self.installing {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }

        let mut outcome = UpdateDialogOutcome::Open;

        let escape_pressed = ui_escape_pressed(ctx);
        let mut close_clicked = false;
        let mut refresh_clicked = false;
        let mut install_clicked = false;
        let mut open_url: Option<String> = None;

        egui::Window::new("Check for Updates")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(470.0, 0.0))
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(format!("Installed version: v{}", self.current_version)).strong(),
                );
                ui.label(
                    RichText::new(
                        "On-demand check against GitHub Releases (RDPTab never phones home automatically).",
                    )
                    .small()
                    .weak(),
                );
                ui.add_space(6.0);

                let prev_pre = self.include_prereleases;
                ui.add_enabled(
                    !self.checking && !self.installing,
                    egui::Checkbox::new(&mut self.include_prereleases, "Include pre-releases (RCs)"),
                );
                if self.include_prereleases != prev_pre {
                    refresh_clicked = true;
                }

                ui.add_space(8.0);
                self.render_status_card(ui, &mut install_clicked, &mut open_url);

                if let Some(msg) = &self.install_status {
                    ui.add_space(6.0);
                    ui.label(RichText::new(msg).small().color(Color32::from_rgb(147, 197, 253)));
                }
                if let Some(err) = &self.install_error {
                    ui.add_space(6.0);
                    ui.label(RichText::new(err).small().color(Color32::from_rgb(248, 113, 113)));
                }

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            !self.checking && !self.installing,
                            egui::Button::new("Check Again"),
                        )
                        .clicked()
                    {
                        refresh_clicked = true;
                    }
                    if ui.button("Releases Page").clicked() {
                        open_url = Some(
                            self.last_check
                                .as_ref()
                                .and_then(|c| c.release_url.clone())
                                .unwrap_or_else(|| DEFAULT_RELEASES_PAGE_URL.to_owned()),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(!self.installing, egui::Button::new("Close"))
                            .clicked()
                        {
                            close_clicked = true;
                        }
                    });
                });
            });

        if let Some(url) = open_url
            && let Err(err) = open_release_url(&url)
        {
            self.install_error = Some(err);
        }
        if refresh_clicked {
            self.start_check();
        } else if install_clicked {
            self.start_install();
        } else if (close_clicked || escape_pressed) && !self.installing {
            outcome = UpdateDialogOutcome::Closed;
        }

        outcome
    }

    fn render_status_card(
        &self,
        ui: &mut egui::Ui,
        install_clicked: &mut bool,
        open_url: &mut Option<String>,
    ) {
        egui::Frame::new()
            .fill(Color32::from_rgb(24, 30, 42))
            .stroke(Stroke::new(1.0, Color32::from_gray(55)))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                if self.checking {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Checking GitHub Releases…");
                    });
                    return;
                }
                let Some(res) = &self.last_check else {
                    ui.label(RichText::new("No check completed yet.").weak());
                    return;
                };
                match res.status {
                    UpdateStatusKind::UpToDate => {
                        let latest = res
                            .latest_version
                            .as_deref()
                            .unwrap_or(self.current_version);
                        ui.label(
                            RichText::new(format!("Up to date (latest: v{latest})"))
                                .strong()
                                .color(Color32::from_rgb(52, 211, 153)),
                        );
                    }
                    UpdateStatusKind::UpdateAvailable => {
                        let latest = res.latest_version.as_deref().unwrap_or("?");
                        let suffix = if res.is_prerelease {
                            " (pre-release)"
                        } else {
                            ""
                        };
                        ui.label(
                            RichText::new(format!("Update available: v{latest}{suffix}"))
                                .strong()
                                .color(Color32::from_rgb(251, 191, 36)),
                        );
                        if let Some(summary) = &res.notes_summary {
                            ui.add_space(4.0);
                            ui.label(RichText::new(summary).small());
                        }
                        ui.add_space(8.0);
                        if res.self_update_supported {
                            if ui
                                .add_enabled(
                                    !self.installing,
                                    egui::Button::new("Install Update (SHA-256 Verified MSI)"),
                                )
                                .clicked()
                            {
                                *install_clicked = true;
                            }
                        } else {
                            if let Some(reason) = &res.self_update_disabled_reason {
                                ui.label(RichText::new(reason).small().weak());
                            }
                            if let Some(url) = &res.release_url
                                && ui.button("Download from GitHub Releases").clicked()
                            {
                                *open_url = Some(url.clone());
                            }
                        }
                    }
                    UpdateStatusKind::Error => {
                        let err = res
                            .error
                            .as_deref()
                            .unwrap_or("Unable to reach GitHub Releases.");
                        ui.label(
                            RichText::new(format!("Update check failed: {err}"))
                                .color(Color32::from_rgb(248, 113, 113)),
                        );
                    }
                }
            });
    }
}

fn ui_escape_pressed(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.key_pressed(egui::Key::Escape))
}
