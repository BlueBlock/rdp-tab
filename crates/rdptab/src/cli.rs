//! Command-line interface for `RDPTab`.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// Fast, native, cross-platform tabbed RDP client powered by `IronRDP`.
#[derive(Debug, Parser)]
#[command(name = "rdptab", version, about)]
pub struct Cli {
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
    /// Launch GUI with synthetic multi-tab dirty-rect GPU demo sessions (offline GPU verification).
    Demo {
        /// Number of synthetic dirty-rect tabs to open on startup.
        #[arg(long, default_value_t = 3)]
        tabs: usize,
    },
    /// Launch GUI and open one or more `.rdp` files read-only as live tabs.
    Open {
        /// Paths to `.rdp` files.
        #[arg(required = true)]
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
