//! In-app Diagnostics & Connection Inspector modal.
//!
//! Surfaces GPU backend/adapter health, Windows Media Foundation H.264 status,
//! single-instance IPC & keyboard hook state, config file paths, per-tab live
//! telemetry (resolution, dirty-rect uploads, RTT, Kerberos/TLS), and a 1-click
//! redacted diagnostic copy button for bug reports.

use std::fmt::Write as _;

use egui::{CornerRadius, Margin, RichText, Stroke, Vec2};
use rdptab_core::redact_host;
use rdptab_platform::PlatformCapabilities;

use crate::ui_theme::UiPalette;

/// Live telemetry snapshot for one open tab displayed in the Diagnostics modal.
#[derive(Debug, Clone)]
pub struct TabDiagnosticRow {
    /// Tab title.
    pub name: String,
    /// Host endpoint (`host:port`).
    pub endpoint: String,
    /// Status summary string.
    pub status: String,
    /// Current remote framebuffer dimensions.
    pub resolution: String,
    /// Cumulative dirty-rect GPU uploads.
    pub dirty_uploads: u64,
    /// Security / transport flags (`Kerberos`, `TLS`, `GW`, `HV`).
    pub transport: String,
}

/// Snapshot passed to [`DiagnosticsDialogState::show`].
#[derive(Debug, Clone)]
pub struct DiagnosticsSnapshot {
    /// Application version string.
    pub version: String,
    /// GPU backend label (`Dx12`, `Metal`, `Vulkan`, etc.).
    pub gpu_backend: String,
    /// GPU adapter name.
    pub gpu_adapter: String,
    /// Platform capability probe cached on demand.
    pub platform: PlatformCapabilities,
    /// Whether the single-instance IPC listener is active.
    pub ipc_active: bool,
    /// Whether OS-level `WH_KEYBOARD_LL` keyboard grab is supported on this OS.
    pub kbd_hook_supported: bool,
    /// Whether the low-level keyboard grab hook is currently armed.
    pub kbd_hook_active: bool,
    /// Path to `hosts.toml` if resolved.
    pub hosts_path: Option<String>,
    /// Path to `known_certs.toml` if resolved.
    pub certs_path: Option<String>,
    /// Path to `window_state.toml` if resolved.
    pub state_path: Option<String>,
    /// Number of pinned TLS certificates.
    pub pinned_cert_count: usize,
    /// Number of saved hosts and credentials.
    pub saved_host_count: usize,
    /// Number of reusable credentials.
    pub saved_cred_count: usize,
    /// Open tab telemetry rows.
    pub tabs: Vec<TabDiagnosticRow>,
}

impl DiagnosticsSnapshot {
    /// Formats a privacy-redacted plain-text diagnostic bundle safe for GitHub issues.
    #[must_use]
    pub fn to_redacted_report(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "RDPTab v{} Diagnostics (redacted)", self.version);
        let _ = writeln!(
            out,
            "OS / Arch:         {} / {}",
            self.platform.os, self.platform.arch
        );
        let _ = writeln!(
            out,
            "GPU Backend:       {} — {}",
            self.gpu_backend, self.gpu_adapter
        );
        let _ = writeln!(
            out,
            "H.264 Decoder:     {} [{}]",
            self.platform.h264_decoder_backend,
            if self.platform.h264_decoder_available {
                "OK"
            } else {
                "MISSING"
            }
        );
        let _ = writeln!(out, "Credential Store:  {}", self.platform.credential_store);
        let _ = writeln!(
            out,
            "Native SSPI:       {}",
            self.platform.native_sspi_available
        );
        let _ = writeln!(
            out,
            "Hyper-V VMConnect: {}",
            self.platform.hyperv_vmconnect_supported
        );
        let _ = writeln!(out, "Single-Instance:   {}", self.ipc_active);
        let _ = writeln!(
            out,
            "Keyboard Hook:     supported={} active={}",
            self.kbd_hook_supported, self.kbd_hook_active
        );
        let _ = writeln!(
            out,
            "Library:           {} hosts, {} credentials, {} pinned certs",
            self.saved_host_count, self.saved_cred_count, self.pinned_cert_count
        );
        if !self.tabs.is_empty() {
            let _ = writeln!(out, "\nOpen Tabs ({}):", self.tabs.len());
            for (idx, tab) in self.tabs.iter().enumerate() {
                let host_only = tab.endpoint.split(':').next().unwrap_or(&tab.endpoint);
                let _ = writeln!(
                    out,
                    "  {}. {} | {} | {} | uploads={} | {}",
                    idx + 1,
                    redact_host(host_only),
                    tab.status,
                    tab.resolution,
                    tab.dirty_uploads,
                    tab.transport
                );
            }
        }
        out
    }
}

/// Interactive state for the Diagnostics & Connection Inspector modal.
#[derive(Debug, Default)]
pub struct DiagnosticsDialogState {
    /// Whether the modal is visible.
    pub open: bool,
    /// Cached platform probe (computed lazily on first open so startup pays zero cost).
    cached_platform: Option<PlatformCapabilities>,
    /// Transient confirmation banner after copying diagnostics.
    pub notice: Option<String>,
}

impl DiagnosticsDialogState {
    /// Opens the modal and lazily probes platform capabilities once.
    pub fn open(&mut self) {
        self.open = true;
        self.notice = None;
        if self.cached_platform.is_none() {
            self.cached_platform = Some(rdptab_platform::probe_platform());
        }
    }

    /// Returns the cached platform capabilities (probing once if needed).
    pub fn platform(&mut self) -> PlatformCapabilities {
        self.cached_platform
            .get_or_insert_with(rdptab_platform::probe_platform)
            .clone()
    }

    /// Renders the Diagnostics modal when open.
    #[allow(clippy::too_many_lines)]
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        snapshot: &DiagnosticsSnapshot,
        palette: UiPalette,
    ) {
        if !self.open {
            return;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.open = false;
            return;
        }

        let mut keep_open = self.open;
        let mut close_clicked = false;
        egui::Window::new("Diagnostics & Connection Inspector")
            .open(&mut keep_open)
            .collapsible(false)
            .resizable(true)
            .default_width(640.0)
            .min_width(480.0)
            .max_height(580.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(palette.chrome_bg)
                    .stroke(Stroke::new(1.0, palette.border_subtle))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        egui::Grid::new("diag_sys_grid")
                            .num_columns(2)
                            .spacing(Vec2::new(16.0, 5.0))
                            .show(ui, |ui| {
                                diag_row(ui, "Version", &format!("v{}", snapshot.version), palette);
                                diag_row(
                                    ui,
                                    "GPU Pipeline",
                                    &format!("{} — {}", snapshot.gpu_backend, snapshot.gpu_adapter),
                                    palette,
                                );
                                diag_row(
                                    ui,
                                    "H.264 / AVC444",
                                    &format!(
                                        "{} ({})",
                                        snapshot.platform.h264_decoder_backend,
                                        if snapshot.platform.h264_decoder_available {
                                            "Ready"
                                        } else {
                                            "Unavailable"
                                        }
                                    ),
                                    palette,
                                );
                                diag_row(
                                    ui,
                                    "Credential Store",
                                    &snapshot.platform.credential_store,
                                    palette,
                                );
                                diag_row(
                                    ui,
                                    "Native SSPI / Hyper-V",
                                    &format!(
                                        "SSPI: {} · VMConnect: {}",
                                        yes_no(snapshot.platform.native_sspi_available),
                                        yes_no(snapshot.platform.hyperv_vmconnect_supported)
                                    ),
                                    palette,
                                );
                                diag_row(
                                    ui,
                                    "IPC & Keyboard Hook",
                                    &format!(
                                        "Single-Instance: {} · LL Hook: {}",
                                        if snapshot.ipc_active { "Active" } else { "Off" },
                                        if snapshot.kbd_hook_active {
                                            "Grabbed"
                                        } else if snapshot.kbd_hook_supported {
                                            "Ready"
                                        } else {
                                            "N/A"
                                        }
                                    ),
                                    palette,
                                );
                                if let Some(p) = &snapshot.hosts_path {
                                    diag_row(ui, "Hosts Library", p, palette);
                                }
                                if let Some(p) = &snapshot.certs_path {
                                    diag_row(ui, "Pinned Certs", p, palette);
                                }
                                if let Some(p) = &snapshot.state_path {
                                    diag_row(ui, "Window State", p, palette);
                                }
                            });
                    });

                ui.add_space(10.0);
                ui.label(
                    RichText::new(format!("Active Sessions ({})", snapshot.tabs.len()))
                        .strong()
                        .color(palette.text_primary),
                );
                ui.add_space(4.0);

                if snapshot.tabs.is_empty() {
                    ui.label(
                        RichText::new("No open RDP tabs.")
                            .small()
                            .color(palette.text_muted),
                    );
                } else {
                    egui::ScrollArea::vertical()
                        .id_salt("diag_tabs_scroll")
                        .max_height(180.0)
                        .show(ui, |ui| {
                            egui::Grid::new("diag_tabs_grid")
                                .num_columns(5)
                                .striped(true)
                                .spacing(Vec2::new(12.0, 5.0))
                                .show(ui, |ui| {
                                    for hdr in ["Tab", "Status", "Resolution", "GPU Uploads", "Transport"] {
                                        ui.label(
                                            RichText::new(hdr)
                                                .small()
                                                .strong()
                                                .color(palette.text_secondary),
                                        );
                                    }
                                    ui.end_row();
                                    for tab in &snapshot.tabs {
                                        ui.label(
                                            RichText::new(&tab.name)
                                                .small()
                                                .strong()
                                                .color(palette.text_primary),
                                        )
                                        .on_hover_text(&tab.endpoint);
                                        ui.label(
                                            RichText::new(&tab.status)
                                                .small()
                                                .color(palette.text_secondary),
                                        );
                                        ui.label(
                                            RichText::new(&tab.resolution)
                                                .monospace()
                                                .small()
                                                .color(palette.text_secondary),
                                        );
                                        ui.label(
                                            RichText::new(tab.dirty_uploads.to_string())
                                                .monospace()
                                                .small()
                                                .color(palette.accent_glow),
                                        );
                                        ui.label(
                                            RichText::new(&tab.transport)
                                                .small()
                                                .color(palette.text_muted),
                                        );
                                        ui.end_row();
                                    }
                                });
                        });
                }

                if let Some(note) = &self.notice {
                    ui.add_space(6.0);
                    ui.label(RichText::new(note).small().color(palette.success));
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .button("Copy Redacted Diagnostics")
                        .on_hover_text(
                            "Copies system/GPU/session health with hostnames replaced by RFC 5737 placeholders (zero passwords or private hosts)",
                        )
                        .clicked()
                    {
                        ui.ctx().copy_text(snapshot.to_redacted_report());
                        self.notice = Some(
                            "Copied privacy-redacted diagnostics to clipboard.".to_owned(),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Close").clicked() {
                            close_clicked = true;
                        }
                    });
                });
            });

        self.open = keep_open && !close_clicked;
    }
}

fn diag_row(ui: &mut egui::Ui, label: &str, value: &str, palette: UiPalette) {
    ui.label(
        RichText::new(label)
            .small()
            .strong()
            .color(palette.text_secondary),
    );
    ui.label(
        RichText::new(value)
            .small()
            .monospace()
            .color(palette.text_primary),
    );
    ui.end_row();
}

const fn yes_no(b: bool) -> &'static str {
    if b { "Yes" } else { "No" }
}
