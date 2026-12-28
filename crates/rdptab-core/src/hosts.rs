//! Local TOML host inventory (`hosts.toml`) with folder groups, tags, and
//! per-host display/channel preferences.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Error returned when loading or saving [`HostLibrary`].
#[derive(Debug, Error)]
pub enum HostLibraryError {
    /// Failed to parse TOML content.
    #[error("failed to parse hosts.toml: {0}")]
    TomlDecode(#[from] toml::de::Error),
    /// Failed to serialize TOML content.
    #[error("failed to serialize hosts.toml: {0}")]
    TomlEncode(#[from] toml::ser::Error),
    /// Filesystem I/O failure.
    #[error("hosts library I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Preferred authentication flow for a host (never stores plaintext passwords).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    /// Use native Windows SSPI SSO (Kerberos/NTLM/CredSSP) when available,
    /// falling back to the OS credential store or prompt.
    #[default]
    SspiSso,
    /// Look up credentials from the OS credential store (`CredMan` / Keychain / Secret Service).
    OsCredentialStore,
    /// Always prompt interactively in memory (zeroized after connect).
    Prompt,
}

/// How the remote desktop scales inside a tab viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScaleMode {
    /// Dynamically resize the remote desktop via `MS-RDPEDISP` to match the tab.
    #[default]
    FitResize,
    /// Keep a fixed remote resolution and GPU-scale to fit the viewport.
    SmartScale,
    /// Render 1:1 native remote pixels with scrollbars when larger than the tab.
    OneToOne,
}

/// Underlying RDP transport target.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TransportKind {
    /// Standard TCP/TLS RDP (optionally via RD Gateway).
    #[default]
    Standard,
    /// Windows Hyper-V Enhanced Session (`ironrdp-vmconnect`) targeting a VM GUID.
    HyperVVmConnect {
        /// Hyper-V VM GUID (for example, `11111111-2222-3333-4444-555555555555`).
        vm_id: String,
        /// Request Enhanced Session mode (`EnhancedMode=1`).
        #[serde(default = "default_true")]
        enhanced_mode: bool,
    },
}

/// A single saved Windows/RDP host entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostEntry {
    /// Stable unique identifier within `hosts.toml`.
    pub id: String,
    /// Human-friendly display name shown in tabs and the sidebar.
    pub name: String,
    /// Folder path in the sidebar (for example, `"Homelab/Windows"`).
    #[serde(default)]
    pub folder: String,
    /// Target hostname or IP address.
    pub address: String,
    /// Target RDP port (defaults to `3389`, or `2179` for Hyper-V `VMConnect`).
    #[serde(default = "default_rdp_port")]
    pub port: u16,
    /// Optional username (never a password).
    #[serde(default)]
    pub username: Option<String>,
    /// Optional domain / workgroup name.
    #[serde(default)]
    pub domain: Option<String>,
    /// Optional RD Gateway (`MS-TSGU`) hostname.
    #[serde(default)]
    pub gateway: Option<String>,
    /// Preferred authentication mode.
    #[serde(default)]
    pub auth: AuthMode,
    /// Preferred scaling / dynamic resize behavior.
    #[serde(default)]
    pub scale_mode: ScaleMode,
    /// Transport type (`standard` or `hyper_v_vm_connect`).
    #[serde(default)]
    pub transport: TransportKind,
    /// Enable clipboard sharing when this tab is active.
    #[serde(default = "default_true")]
    pub clipboard: bool,
    /// Enable audio playback when this tab is active.
    #[serde(default = "default_true")]
    pub audio: bool,
    /// Explicit local directories redirected over `rdpdr` (never blind `*`).
    #[serde(default)]
    pub shared_folders: Vec<PathBuf>,
    /// Optional search tags.
    #[serde(default)]
    pub tags: Vec<String>,
}

impl HostEntry {
    /// Builds a clean Quick Connect entry from a `host`, `host:port`, or `user@host:port` string.
    pub fn from_quick_connect(input: &str) -> Option<Self> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (username, host_part) = match trimmed.rsplit_once('@') {
            Some((u, h)) if !u.is_empty() && !h.is_empty() => (Some(u.to_owned()), h),
            _ => (None, trimmed),
        };
        let (address, port) = split_host_port(host_part, default_rdp_port())?;
        Some(Self {
            id: format!("quick:{address}:{port}"),
            name: address.clone(),
            folder: String::new(),
            address,
            port,
            username,
            domain: None,
            gateway: None,
            auth: AuthMode::default(),
            scale_mode: ScaleMode::default(),
            transport: TransportKind::Standard,
            clipboard: true,
            audio: true,
            shared_folders: Vec::new(),
            tags: Vec::new(),
        })
    }

    /// Returns the canonical `host:port` endpoint string.
    pub fn endpoint(&self) -> String {
        if self.address.contains(':') && !self.address.starts_with('[') {
            format!("[{}]:{}", self.address, self.port)
        } else {
            format!("{}:{}", self.address, self.port)
        }
    }
}

/// Root document stored in `hosts.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HostLibrary {
    /// Schema version (currently `1`).
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Directories scanned read-only for existing `.rdp` files.
    #[serde(default)]
    pub rdp_watch_dirs: Vec<PathBuf>,
    /// Saved host entries.
    #[serde(default)]
    pub hosts: Vec<HostEntry>,
}

impl HostLibrary {
    /// Parses a [`HostLibrary`] from a UTF-8 TOML string.
    pub fn from_toml_str(input: &str) -> Result<Self, HostLibraryError> {
        Ok(toml::from_str(input)?)
    }

    /// Serializes this [`HostLibrary`] as pretty TOML.
    pub fn to_toml_string(&self) -> Result<String, HostLibraryError> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Filters hosts by case-insensitive substring across name, address, folder, and tags.
    pub fn search<'a>(&'a self, query: &str) -> Vec<&'a HostEntry> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return self.hosts.iter().collect();
        }
        self.hosts
            .iter()
            .filter(|h| {
                h.name.to_ascii_lowercase().contains(&q)
                    || h.address.to_ascii_lowercase().contains(&q)
                    || h.folder.to_ascii_lowercase().contains(&q)
                    || h.tags.iter().any(|t| t.to_ascii_lowercase().contains(&q))
            })
            .collect()
    }
}

/// Splits `host`, `host:port`, or `[ipv6]:port` into `(address, port)`.
pub fn split_host_port(input: &str, default_port: u16) -> Option<(String, u16)> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (addr, after) = rest.split_once(']')?;
        if addr.is_empty() {
            return None;
        }
        if after.is_empty() {
            return Some((addr.to_owned(), default_port));
        }
        let port = after.strip_prefix(':')?.parse::<u16>().ok()?;
        return Some((addr.to_owned(), port));
    }
    if trimmed.matches(':').count() == 1
        && let Some((addr, port_str)) = trimmed.rsplit_once(':')
    {
        if addr.is_empty() {
            return None;
        }
        let port = port_str.parse::<u16>().ok()?;
        return Some((addr.to_owned(), port));
    }
    Some((trimmed.to_owned(), default_port))
}

const fn default_rdp_port() -> u16 {
    3389
}

const fn default_schema_version() -> u32 {
    1
}

const fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_connect_parses_user_host_and_port() {
        let h = HostEntry::from_quick_connect("admin@win-box-01.example.invalid:3390").unwrap();
        assert_eq!(h.username.as_deref(), Some("admin"));
        assert_eq!(h.address, "win-box-01.example.invalid");
        assert_eq!(h.port, 3390);
        assert_eq!(h.endpoint(), "win-box-01.example.invalid:3390");
    }

    #[test]
    fn quick_connect_parses_ipv6_brackets() {
        let h = HostEntry::from_quick_connect("[::1]:3389").unwrap();
        assert_eq!(h.address, "::1");
        assert_eq!(h.port, 3389);
        assert_eq!(h.endpoint(), "[::1]:3389");
    }

    #[test]
    fn host_library_round_trips_toml() {
        let mut lib = HostLibrary::default();
        lib.hosts.push(HostEntry {
            id: "vm-01".to_owned(),
            name: "Win11 Build Box".to_owned(),
            folder: "Lab/Windows".to_owned(),
            address: "192.0.2.10".to_owned(),
            port: 3389,
            username: Some("builder".to_owned()),
            domain: None,
            gateway: None,
            auth: AuthMode::SspiSso,
            scale_mode: ScaleMode::FitResize,
            transport: TransportKind::Standard,
            clipboard: true,
            audio: false,
            shared_folders: vec![],
            tags: vec!["rust".to_owned(), "win11".to_owned()],
        });

        let toml_text = lib.to_toml_string().unwrap();
        let decoded = HostLibrary::from_toml_str(&toml_text).unwrap();
        assert_eq!(lib, decoded);
        assert_eq!(decoded.search("rust").len(), 1);
        assert_eq!(decoded.search("nonexistent").len(), 0);
    }
}
