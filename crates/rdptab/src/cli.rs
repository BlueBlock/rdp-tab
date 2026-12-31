//! Command-line interface for `RDPTab`.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// Fast, native, cross-platform tabbed RDP client powered by `IronRDP`.
#[derive(Debug, Parser)]
#[command(name = "rdptab", version, about)]
pub struct Cli {
    /// Force opening a separate `RDPTab` window instead of handing off to an already-running instance.
    #[arg(long, global = true)]
    pub new_window: bool,
    /// Optional subcommand; omitting launches the tabbed desktop GUI.
    #[command(subcommand)]
    pub command: Option<Commands>,
}

/// Supported CLI subcommands.
#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Probe GPU backend (DX12/Metal/Vulkan), H.264 decoder, SSPI, and OS credential store.
    Doctor {
        /// Output machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Inspect saved hosts and read-only `.rdp` folders.
    Hosts {
        /// Optional `.rdp` folder(s) to scan read-only.
        #[arg(long = "dir")]
        dirs: Vec<PathBuf>,
        /// Output machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Discover Windows Hyper-V VMs (names, GUIDs, states) via native WMI for `VMConnect` tabs.
    Hyperv {
        /// Target Hyper-V host (`localhost` when omitted).
        #[arg(long)]
        host: Option<String>,
        /// Output machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// On-demand check for GitHub Releases updates and opt-in SHA-256 verified Windows MSI upgrade.
    Update {
        /// Download, SHA-256 verify, and launch the Windows MSI installer (Windows only).
        #[arg(long)]
        install: bool,
        /// Include pre-release builds (enabled automatically when running a pre-release build).
        #[arg(long)]
        prerelease: bool,
        /// With `--install`, verify release metadata and `SHA256SUMS` without downloading or running `msiexec`.
        #[arg(long)]
        dry_run: bool,
        /// Output machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Launch GUI with synthetic multi-tab dirty-rect GPU demo sessions (offline GPU verification).
    Demo {
        /// Number of synthetic dirty-rect tabs to open on startup.
        #[arg(long, default_value_t = 3)]
        tabs: usize,
    },
    /// Launch GUI and open zero or more `.rdp` files read-only as live tabs.
    ///
    /// Accepting zero paths allows desktop launchers (`Exec=rdptab open %F`) to start the GUI
    /// cleanly both with and without `.rdp` file arguments.
    Open {
        /// Paths to `.rdp` files.
        files: Vec<PathBuf>,
    },
    /// Launch GUI and connect to a live RDP host (`host`, `host:port`, or `user@host:port`).
    Connect {
        /// Target host specification.
        target: String,
        /// Optional username (never pass passwords on the command line).
        #[arg(short, long)]
        user: Option<String>,
        /// Optional Windows domain / workgroup name.
        #[arg(short, long)]
        domain: Option<String>,
        /// Optional RD Gateway (`MS-TSGU`) hostname (`host` or `host:port`).
        #[arg(long)]
        gateway: Option<String>,
        /// Connect to a Hyper-V VM console by VM GUID (Windows only, defaults to port 2179).
        #[arg(long, value_name = "VM_GUID")]
        vmconnect: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_subcommand_accepts_zero_files_for_desktop_launcher() {
        let cli = Cli::try_parse_from(["rdptab", "open"]).expect("zero-arg `rdptab open` parses");
        assert!(matches!(cli.command, Some(Commands::Open { files }) if files.is_empty()));
    }

    #[test]
    fn open_subcommand_accepts_multiple_rdp_files() {
        let cli = Cli::try_parse_from(["rdptab", "open", "a.rdp", "b.rdp"])
            .expect("multi-file `rdptab open` parses");
        assert!(matches!(
            cli.command,
            Some(Commands::Open { files }) if files == vec![PathBuf::from("a.rdp"), PathBuf::from("b.rdp")]
        ));
    }

    #[test]
    fn update_subcommand_parses_flags() {
        let cli = Cli::try_parse_from([
            "rdptab",
            "update",
            "--install",
            "--prerelease",
            "--dry-run",
            "--json",
        ])
        .expect("`rdptab update` flags parse");
        assert!(matches!(
            cli.command,
            Some(Commands::Update {
                install: true,
                prerelease: true,
                dry_run: true,
                json: true,
            })
        ));
    }
}
