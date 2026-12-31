#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

//! Entrypoint for the `rdptab` CLI and native GPU tabbed RDP client.

mod app;
mod certs_dialog;
mod cli;
mod cred_dialog;
mod diagnostics_dialog;
mod dialogs;
mod folders_popover;
mod fullscreen_bar;
mod host_dialog;
mod hyperv_ui;
mod keymap;
mod settings_dialog;
mod sidebar;
mod switcher_ui;
mod tab_wall;
mod ui_theme;
mod update_dialog;
mod watcher;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser as _;
use rdptab_core::{
    HostEntry, HostLibrary, ImportedRdp, TransportKind, UpdateStatusKind, parse_rdp_bytes,
    scan_rdp_directory_recursive,
};
use rdptab_gpu::{GpuProbeResult, probe_gpu};
use rdptab_platform::{
    HyperVVmInfo, IpcLaunchMessage, PlatformCapabilities, attach_parent_console, check_for_updates,
    discover_hyperv_vms, hosts_library_path, install_update, normalize_hyperv_host, probe_platform,
    show_fatal_error_dialog, try_handoff_to_running_instance, write_error_log,
};
use serde::Serialize;

use crate::app::{GuiLaunchOptions, run_gui};
use crate::cli::{Cli, Commands};

#[derive(Debug, Serialize)]
struct DoctorReport {
    version: &'static str,
    status: &'static str,
    platform: PlatformCapabilities,
    gpu: Option<GpuProbeResult>,
}

#[derive(Debug, Serialize)]
struct HostsReport {
    hosts_file: Option<String>,
    saved_hosts: Vec<HostEntry>,
    watch_dirs: Vec<String>,
    imported_rdp: Vec<ImportedRdp>,
    errors: Vec<(String, String)>,
}

#[allow(clippy::too_many_lines)]
fn main() -> ExitCode {
    attach_parent_console();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let cli = Cli::parse();
    let new_window = cli.new_window;
    match cli.command {
        Some(Commands::Doctor { json }) => run_doctor(json),
        Some(Commands::Hosts { dirs, json }) => run_hosts(&dirs, json),
        Some(Commands::Hyperv { host, json }) => run_hyperv(host.as_deref(), json),
        Some(Commands::Update {
            install,
            prerelease,
            dry_run,
            json,
        }) => run_update(UpdateCliOpts {
            install,
            prerelease,
            dry_run,
            as_json: json,
        }),
        Some(Commands::Demo { tabs }) => launch_or_exit(GuiLaunchOptions {
            initial_hosts: Vec::new(),
            demo_tabs: tabs.clamp(1, 12),
            skip_single_instance: true,
        }),
        Some(Commands::Open { files }) => {
            let mut hosts = Vec::new();
            for path in files {
                match std::fs::read(&path)
                    .map_err(|e| e.to_string())
                    .and_then(|b| {
                        parse_rdp_bytes(&b, Some(path.clone())).map_err(|e| e.to_string())
                    }) {
                    Ok(rdp) => hosts.push(rdp.host),
                    Err(err) => {
                        eprintln!("error: failed to import {}: {err}", path.display());
                        return ExitCode::from(2);
                    }
                }
            }
            if !new_window {
                let msg = IpcLaunchMessage {
                    open_rdp_files: Vec::new(),
                    connect_hosts: hosts.clone(),
                    focus_only: hosts.is_empty(),
                };
                if try_handoff_to_running_instance(&msg) {
                    return ExitCode::SUCCESS;
                }
            }
            launch_or_exit(GuiLaunchOptions {
                initial_hosts: hosts,
                demo_tabs: 0,
                skip_single_instance: new_window,
            })
        }
        Some(Commands::Connect {
            target,
            user,
            domain,
            gateway,
            vmconnect,
        }) => {
            let Some(mut host) = HostEntry::from_quick_connect(&target) else {
                eprintln!("error: invalid target `{target}`");
                return ExitCode::from(2);
            };
            if let Some(u) = user.filter(|s| !s.trim().is_empty()) {
                host.username = Some(u);
            }
            if let Some(d) = domain.filter(|s| !s.trim().is_empty()) {
                host.domain = Some(d);
            }
            if let Some(gw) = gateway.filter(|s| !s.trim().is_empty()) {
                host.gateway = Some(gw);
            }
            if let Some(vm_id) = vmconnect.filter(|s| !s.trim().is_empty()) {
                // Default to Hyper-V VMConnect port 2179 when the user didn't specify a custom port.
                if !target.contains(':') || target.ends_with(']') {
                    host.port = 2179;
                }
                host.transport = TransportKind::HyperVVmConnect {
                    vm_id,
                    enhanced_mode: true,
                };
            }
            if !new_window {
                let msg = IpcLaunchMessage {
                    open_rdp_files: Vec::new(),
                    connect_hosts: vec![host.clone()],
                    focus_only: false,
                };
                if try_handoff_to_running_instance(&msg) {
                    return ExitCode::SUCCESS;
                }
            }
            launch_or_exit(GuiLaunchOptions {
                initial_hosts: vec![host],
                demo_tabs: 0,
                skip_single_instance: new_window,
            })
        }
        None => {
            if !new_window {
                let msg = IpcLaunchMessage {
                    open_rdp_files: Vec::new(),
                    connect_hosts: Vec::new(),
                    focus_only: true,
                };
                if try_handoff_to_running_instance(&msg) {
                    return ExitCode::SUCCESS;
                }
            }
            launch_or_exit(GuiLaunchOptions {
                skip_single_instance: new_window,
                ..GuiLaunchOptions::default()
            })
        }
    }
}

fn launch_or_exit(opts: GuiLaunchOptions) -> ExitCode {
    install_gui_panic_hook();
    match run_gui(opts) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            report_fatal_gui_error("RDPTab failed to start", &err);
            ExitCode::from(2)
        }
    }
}

fn install_gui_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default_hook(info);
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("unexpected panic");
        let loc = info.location().map_or_else(
            || "unknown location".to_owned(),
            |l| format!("{}:{}:{}", l.file(), l.line(), l.column()),
        );
        let detail = format!(
            "RDPTab v{} panicked at {loc}:\n{msg}",
            env!("CARGO_PKG_VERSION")
        );
        report_fatal_gui_error("RDPTab encountered an unexpected error", &detail);
    }));
}

fn report_fatal_gui_error(title: &str, detail: &str) {
    eprintln!("error: {detail}");
    let log_note = write_error_log(&format!("{title}\n\n{detail}\n"))
        .map_or_else(String::new, |p| {
            format!("\n\nDiagnostic log written to:\n{}", p.display())
        });
    show_fatal_error_dialog(title, &format!("{detail}{log_note}"));
}

fn run_doctor(as_json: bool) -> ExitCode {
    let platform = probe_platform();
    let gpu = probe_gpu();
    let healthy =
        gpu.as_ref().is_some_and(|g| g.preferred_backend_active) && platform.h264_decoder_available;
    let status = if healthy {
        "ok"
    } else if gpu.is_some() {
        "degraded"
    } else {
        "error"
    };

    let report = DoctorReport {
        version: env!("CARGO_PKG_VERSION"),
        status,
        platform,
        gpu,
    };

    if as_json {
        match serde_json::to_string_pretty(&report) {
            Ok(out) => println!("{out}"),
            Err(err) => {
                eprintln!("error: failed to serialize doctor JSON: {err}");
                return ExitCode::from(2);
            }
        }
    } else {
        println!("RDPTab v{} — Doctor ({})", report.version, report.status);
        println!(
            "  OS / Arch:         {} / {} (theme: {:?})",
            report.platform.os, report.platform.arch, report.platform.system_theme
        );
        println!("  Credential Store:  {}", report.platform.credential_store);
        println!(
            "  H.264 Decoder:     {} [{}]",
            report.platform.h264_decoder_backend,
            if report.platform.h264_decoder_available {
                "OK"
            } else {
                "MISSING"
            }
        );
        println!(
            "  Native SSPI SSO:   {}",
            if report.platform.native_sspi_available {
                "Available"
            } else {
                "Not available"
            }
        );
        println!(
            "  Hyper-V VMConnect: {}",
            if report.platform.hyperv_vmconnect_supported {
                "Supported"
            } else {
                "Windows only"
            }
        );
        match &report.gpu {
            Some(g) => println!(
                "  GPU Backend:       {} — {} ({}, {})",
                g.backend, g.adapter_name, g.device_type, g.driver
            ),
            None => println!("  GPU Backend:       NONE"),
        }
    }

    match status {
        "ok" => ExitCode::SUCCESS,
        "degraded" => ExitCode::from(1),
        _ => ExitCode::from(2),
    }
}

fn run_hosts(dirs: &[PathBuf], as_json: bool) -> ExitCode {
    let hosts_path = hosts_library_path();
    let mut errors = Vec::new();
    let mut library = match hosts_path.as_deref() {
        Some(path) => match HostLibrary::load_from_file(path) {
            Ok(lib) => lib,
            Err(err) => {
                errors.push((path.display().to_string(), err.to_string()));
                HostLibrary::default()
            }
        },
        None => HostLibrary::default(),
    };

    // Combine watched directories persisted in `hosts.toml` with CLI `--dir` overrides (deduplicated).
    for dir in dirs {
        let _ = library.add_watch_dir(dir);
    }
    let scan_dirs = library.rdp_watch_dirs;

    let mut imported_rdp = Vec::new();
    for dir in &scan_dirs {
        match scan_rdp_directory_recursive(dir, 4) {
            Ok(scan) => {
                imported_rdp.extend(scan.imported);
                for (p, msg) in scan.errors {
                    errors.push((p.display().to_string(), msg));
                }
            }
            Err(err) => errors.push((dir.display().to_string(), err.to_string())),
        }
    }

    let report = HostsReport {
        hosts_file: hosts_path.map(|p| p.display().to_string()),
        saved_hosts: library.hosts,
        watch_dirs: scan_dirs.iter().map(|d| d.display().to_string()).collect(),
        imported_rdp,
        errors,
    };

    if as_json {
        match serde_json::to_string_pretty(&report) {
            Ok(out) => println!("{out}"),
            Err(err) => {
                eprintln!("error: failed to serialize hosts JSON: {err}");
                return ExitCode::from(2);
            }
        }
    } else if report.saved_hosts.is_empty() && report.imported_rdp.is_empty() {
        println!(
            "No saved hosts in hosts.toml or discovered .rdp files (pass --dir <folder> to scan .rdp files)."
        );
    } else {
        if !report.saved_hosts.is_empty() {
            println!("Saved hosts ({}):", report.saved_hosts.len());
            for host in &report.saved_hosts {
                let folder = if host.folder.is_empty() {
                    "-"
                } else {
                    host.folder.as_str()
                };
                println!(
                    "  {:<26} {:<30} folder={:<18} auth={:?}",
                    host.name,
                    host.endpoint(),
                    folder,
                    host.auth
                );
            }
        }
        if !report.imported_rdp.is_empty() {
            println!("Discovered .rdp files ({}):", report.imported_rdp.len());
            for item in &report.imported_rdp {
                println!(
                    "  {:<26} {:<30} signed={}",
                    item.host.name,
                    item.host.endpoint(),
                    item.is_signed
                );
            }
        }
    }

    if report.errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[derive(Debug, Serialize)]
struct HypervReport {
    host: String,
    vms: Vec<HyperVVmInfo>,
    error: Option<String>,
}

fn run_hyperv(host: Option<&str>, as_json: bool) -> ExitCode {
    let normalized = match normalize_hyperv_host(host) {
        Ok(h) => h,
        Err(err) => {
            if as_json {
                let report = HypervReport {
                    host: host.unwrap_or("localhost").to_owned(),
                    vms: Vec::new(),
                    error: Some(err.to_string()),
                };
                if let Ok(out) = serde_json::to_string_pretty(&report) {
                    println!("{out}");
                }
            } else {
                eprintln!("error: {err}");
            }
            return ExitCode::from(2);
        }
    };

    let (vms, error, exit_code) = match discover_hyperv_vms(Some(&normalized)) {
        Ok(vms) => (vms, None, ExitCode::SUCCESS),
        Err(err) => (Vec::new(), Some(err.to_string()), ExitCode::from(1)),
    };

    if as_json {
        let report = HypervReport {
            host: normalized,
            vms,
            error,
        };
        match serde_json::to_string_pretty(&report) {
            Ok(out) => println!("{out}"),
            Err(err) => {
                eprintln!("error: failed to serialize Hyper-V JSON: {err}");
                return ExitCode::from(2);
            }
        }
    } else if let Some(err) = error {
        eprintln!("Hyper-V discovery ({normalized}): {err}");
    } else if vms.is_empty() {
        println!("No Hyper-V VMs discovered on {normalized}.");
    } else {
        println!("Hyper-V VMs on {normalized} ({}):", vms.len());
        for vm in &vms {
            println!(
                "  {:<26} {:<10} enhanced={:<5} guid={}",
                vm.name,
                vm.state.label(),
                vm.enhanced_session_supported,
                vm.vm_id
            );
        }
    }

    exit_code
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy)]
struct UpdateCliOpts {
    install: bool,
    prerelease: bool,
    dry_run: bool,
    as_json: bool,
}

fn run_update(opts: UpdateCliOpts) -> ExitCode {
    let current = env!("CARGO_PKG_VERSION");

    if opts.install {
        match install_update(current, opts.prerelease, opts.dry_run, false) {
            Ok(res) => {
                if opts.as_json {
                    match serde_json::to_string_pretty(&res) {
                        Ok(out) => println!("{out}"),
                        Err(err) => {
                            eprintln!("error: failed to serialize update install JSON: {err}");
                            return ExitCode::from(2);
                        }
                    }
                } else {
                    println!("{}", res.message);
                    if !res.sha256.is_empty() {
                        println!("  Asset:   {}", res.msi_asset_name);
                        println!("  SHA-256: {}", res.sha256);
                    }
                    if let Some(log) = &res.msi_log_path {
                        println!("  MSI log: {log}");
                    }
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                if opts.as_json {
                    let payload = serde_json::json!({
                        "status": "error",
                        "current_version": current,
                        "dry_run": opts.dry_run,
                        "error": err,
                    });
                    if let Ok(out) = serde_json::to_string_pretty(&payload) {
                        println!("{out}");
                    }
                } else {
                    eprintln!("error: {err}");
                }
                ExitCode::from(2)
            }
        }
    } else {
        let res = check_for_updates(current, opts.prerelease);
        if opts.as_json {
            match serde_json::to_string_pretty(&res) {
                Ok(out) => println!("{out}"),
                Err(err) => {
                    eprintln!("error: failed to serialize update check JSON: {err}");
                    return ExitCode::from(2);
                }
            }
        } else {
            match res.status {
                UpdateStatusKind::UpToDate => {
                    let latest = res.latest_version.as_deref().unwrap_or(current);
                    println!(
                        "RDPTab v{} is up to date (latest: v{latest}).",
                        res.current_version
                    );
                }
                UpdateStatusKind::UpdateAvailable => {
                    let latest = res.latest_version.as_deref().unwrap_or("?");
                    let pre_note = if res.is_prerelease {
                        " (pre-release)"
                    } else {
                        ""
                    };
                    println!(
                        "Update available: RDPTab v{latest}{pre_note} (installed: v{}).",
                        res.current_version
                    );
                    if let Some(url) = &res.release_url {
                        println!("  Release: {url}");
                    }
                    if res.self_update_supported {
                        println!("  Upgrade: rdptab update --install");
                    } else if let Some(reason) = &res.self_update_disabled_reason {
                        println!("  Note:    {reason}");
                    }
                }
                UpdateStatusKind::Error => {
                    eprintln!(
                        "Update check failed: {}",
                        res.error.as_deref().unwrap_or("unknown error")
                    );
                }
            }
        }
        ExitCode::from(res.exit_code())
    }
}
