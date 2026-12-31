//! Local TOML host inventory (`hosts.toml`) with folder groups, tags, and
//! per-host display/channel preferences.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use thiserror::Error;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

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

/// Metadata for a named reusable credential stored in `hosts.toml`.
///
/// The password itself is never written to `hosts.toml` — it lives exclusively in the
/// native OS credential store (`CredMan` / Keychain / Secret Service) keyed by
/// `cred/<id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialEntry {
    /// Stable unique slug identifier within `hosts.toml` (e.g. `"homelab-admin"`).
    pub id: String,
    /// Human-friendly display name shown in the sidebar and host pickers.
    pub name: String,
    /// Account username (for example, `"Administrator"` or `"user@domain"`).
    pub username: String,
    /// Optional Windows domain / workgroup name.
    #[serde(default)]
    pub domain: Option<String>,
}

impl CredentialEntry {
    /// Formats `DOMAIN\username` when a domain is present, otherwise `username`.
    pub fn account_display(&self) -> String {
        match self.domain.as_deref().filter(|d| !d.trim().is_empty()) {
            Some(dom) => format!("{}\\{}", dom.trim(), self.username.trim()),
            None => self.username.trim().to_owned(),
        }
    }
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
    /// Optional ID of a named reusable [`CredentialEntry`] in [`HostLibrary::credentials`].
    #[serde(default)]
    pub credential_id: Option<String>,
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
            credential_id: None,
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostLibrary {
    /// Schema version (currently `1`).
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Directories scanned read-only for existing `.rdp` files.
    #[serde(default)]
    pub rdp_watch_dirs: Vec<PathBuf>,
    /// Named reusable credentials (metadata only; secrets stay in the OS credential store).
    #[serde(default)]
    pub credentials: Vec<CredentialEntry>,
    /// Saved host entries.
    #[serde(default)]
    pub hosts: Vec<HostEntry>,
}

impl Default for HostLibrary {
    fn default() -> Self {
        Self {
            schema_version: default_schema_version(),
            rdp_watch_dirs: Vec::new(),
            credentials: Vec::new(),
            hosts: Vec::new(),
        }
    }
}

/// Recursive folder tree node built from [`HostLibrary`] for sidebar display.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FolderNode {
    /// Segment display name (empty string for the synthetic root node).
    pub name: String,
    /// Normalized slash-delimited full folder path (e.g. `"Homelab/Windows"`).
    pub full_path: String,
    /// Nested child folders sorted alphabetically.
    pub children: Vec<Self>,
    /// Saved hosts directly inside this folder, sorted alphabetically by name.
    pub hosts: Vec<HostEntry>,
}

impl FolderNode {
    /// Returns the total count of hosts in this folder and all descendants.
    pub fn total_hosts(&self) -> usize {
        self.hosts.len() + self.children.iter().map(Self::total_hosts).sum::<usize>()
    }

    /// Returns `true` if this folder and all descendants contain zero hosts.
    pub fn is_empty(&self) -> bool {
        self.total_hosts() == 0
    }
}

/// Normalizes a folder path into canonical forward-slash segments (`"Homelab/Windows"`).
pub fn normalize_folder_path(raw: &str) -> String {
    raw.replace('\\', "/")
        .split('/')
        .map(str::trim)
        .filter(|seg| !seg.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

/// Trims, strips leading `#`, and case-insensitively deduplicates tag strings while
/// preserving first-seen casing and order.
pub fn normalize_tags<I, S>(tags: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen = Vec::<String>::new();
    let mut out = Vec::<String>::new();
    for raw in tags {
        let cleaned = raw.as_ref().trim().trim_start_matches('#').trim();
        if cleaned.is_empty() {
            continue;
        }
        let lower = cleaned.to_ascii_lowercase();
        if !seen.contains(&lower) {
            seen.push(lower);
            out.push(cleaned.to_owned());
        }
    }
    out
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

    /// Loads a [`HostLibrary`] from disk, returning an empty library when `path` does not exist.
    pub fn load_from_file(path: &Path) -> Result<Self, HostLibraryError> {
        match std::fs::read_to_string(path) {
            Ok(content) => Self::from_toml_str(&content),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(HostLibraryError::Io(err)),
        }
    }

    /// Persists this [`HostLibrary`] atomically via a sibling temporary file, fsync, and rename.
    pub fn save_to_file_atomic(&self, path: &Path) -> Result<(), HostLibraryError> {
        let content = self.to_toml_string()?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("hosts.toml");
        let tmp_path =
            path.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));

        let write_result = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&tmp_path)?;
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(HostLibraryError::Io(err));
        }

        if let Err(err) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(HostLibraryError::Io(err));
        }
        Ok(())
    }

    /// Generates a unique slug identifier derived from `hint` (display name or address).
    pub fn next_unique_id(&self, hint: &str) -> String {
        let mut slug = String::new();
        let mut last_dash = false;
        for ch in hint.trim().chars() {
            if ch.is_ascii_alphanumeric() {
                slug.push(ch.to_ascii_lowercase());
                last_dash = false;
            } else if !last_dash && !slug.is_empty() {
                slug.push('-');
                last_dash = true;
            }
        }
        let base = slug.trim_matches('-');
        let base = if base.is_empty() { "host" } else { base };
        if !self.hosts.iter().any(|h| h.id.eq_ignore_ascii_case(base)) {
            return base.to_owned();
        }
        for n in 2u32.. {
            let candidate = format!("{base}-{n}");
            if !self
                .hosts
                .iter()
                .any(|h| h.id.eq_ignore_ascii_case(&candidate))
            {
                return candidate;
            }
        }
        unreachable!("u32 sequence exhausted")
    }

    /// Inserts a new host or updates an existing host matching `entry.id`.
    ///
    /// Normalizes folder paths, tags, and trimmed fields, and guarantees a non-empty unique `id`.
    /// Returns the final persisted host ID.
    pub fn upsert_host(&mut self, entry: HostEntry) -> String {
        let mut name = entry.name.trim().to_owned();
        let address = entry.address.trim().to_owned();
        if name.is_empty() {
            name.clone_from(&address);
        }
        let folder = normalize_folder_path(&entry.folder);
        let tags = normalize_tags(&entry.tags);
        let username = entry
            .username
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let domain = entry
            .domain
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let credential_id = entry
            .credential_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let gateway = entry
            .gateway
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let shared_folders = dedup_paths(entry.shared_folders);

        let trimmed_id = entry.id.trim().to_owned();
        let id = if trimmed_id.is_empty() {
            let hint = if name.is_empty() {
                address.as_str()
            } else {
                name.as_str()
            };
            self.next_unique_id(hint)
        } else {
            trimmed_id
        };

        let normalized = HostEntry {
            id: id.clone(),
            name,
            folder,
            address,
            port: entry.port,
            username,
            domain,
            credential_id,
            gateway,
            auth: entry.auth,
            scale_mode: entry.scale_mode,
            transport: entry.transport,
            clipboard: entry.clipboard,
            audio: entry.audio,
            shared_folders,
            tags,
        };

        if let Some(existing) = self.hosts.iter_mut().find(|h| h.id == id) {
            *existing = normalized;
        } else {
            self.hosts.push(normalized);
        }
        id
    }

    /// Generates a unique slug identifier for a named [`CredentialEntry`].
    pub fn next_unique_credential_id(&self, hint: &str) -> String {
        let mut slug = String::new();
        let mut last_dash = false;
        for ch in hint.trim().chars() {
            if ch.is_ascii_alphanumeric() {
                slug.push(ch.to_ascii_lowercase());
                last_dash = false;
            } else if !last_dash && !slug.is_empty() {
                slug.push('-');
                last_dash = true;
            }
        }
        let base = slug.trim_matches('-');
        let base = if base.is_empty() { "cred" } else { base };
        if !self
            .credentials
            .iter()
            .any(|c| c.id.eq_ignore_ascii_case(base))
        {
            return base.to_owned();
        }
        for n in 2u32.. {
            let candidate = format!("{base}-{n}");
            if !self
                .credentials
                .iter()
                .any(|c| c.id.eq_ignore_ascii_case(&candidate))
            {
                return candidate;
            }
        }
        unreachable!("u32 sequence exhausted")
    }

    /// Inserts a new reusable credential or updates an existing one matching `entry.id`.
    /// Returns the final persisted credential ID.
    pub fn upsert_credential(&mut self, entry: CredentialEntry) -> String {
        let username = entry.username.trim().to_owned();
        let domain = entry
            .domain
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let mut name = entry.name.trim().to_owned();
        if name.is_empty() {
            name = match domain.as_deref() {
                Some(dom) => format!("{dom}\\{username}"),
                None => username.clone(),
            };
        }

        let trimmed_id = entry.id.trim().to_owned();
        let id = if trimmed_id.is_empty() {
            self.next_unique_credential_id(&name)
        } else {
            trimmed_id
        };

        let normalized = CredentialEntry {
            id: id.clone(),
            name,
            username,
            domain,
        };
        if let Some(existing) = self.credentials.iter_mut().find(|c| c.id == id) {
            *existing = normalized;
        } else {
            self.credentials.push(normalized);
        }
        id
    }

    /// Removes the reusable credential with `id` and unlinks it from any saved hosts
    /// referencing it so no dangling `credential_id` values remain.
    pub fn remove_credential(&mut self, id: &str) -> Option<CredentialEntry> {
        let idx = self.credentials.iter().position(|c| c.id == id)?;
        let removed = self.credentials.remove(idx);
        for host in &mut self.hosts {
            if host.credential_id.as_deref() == Some(id) {
                host.credential_id = None;
            }
        }
        Some(removed)
    }

    /// Looks up a reusable credential by its stable `id`.
    pub fn credential_by_id(&self, id: &str) -> Option<&CredentialEntry> {
        self.credentials.iter().find(|c| c.id == id)
    }

    /// Returns the number of saved hosts currently linked to credential `id`.
    pub fn hosts_using_credential(&self, id: &str) -> usize {
        self.hosts
            .iter()
            .filter(|h| h.credential_id.as_deref() == Some(id))
            .count()
    }

    /// Returns saved credentials matching the optional search query, sorted by name.
    pub fn search_credentials(&self, query: &str) -> Vec<&CredentialEntry> {
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        let mut matched: Vec<&CredentialEntry> = self
            .credentials
            .iter()
            .filter(|c| {
                if tokens.is_empty() {
                    return true;
                }
                let haystack = format!(
                    "{} {} {} {}",
                    c.name.to_ascii_lowercase(),
                    c.username.to_ascii_lowercase(),
                    c.domain.as_deref().unwrap_or_default().to_ascii_lowercase(),
                    c.account_display().to_ascii_lowercase(),
                );
                tokens.iter().all(|tok| haystack.contains(tok))
            })
            .collect();
        matched.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        });
        matched
    }

    /// Removes the host with the matching `id`, returning it if found.
    pub fn remove_host(&mut self, id: &str) -> Option<HostEntry> {
        let idx = self.hosts.iter().position(|h| h.id == id)?;
        Some(self.hosts.remove(idx))
    }

    /// Looks up a saved host by its stable `id`.
    pub fn host_by_id(&self, id: &str) -> Option<&HostEntry> {
        self.hosts.iter().find(|h| h.id == id)
    }

    /// Returns all saved hosts in `folder_path` or any nested subfolder (sorted by folder, then name).
    pub fn hosts_in_folder(&self, folder_path: &str) -> Vec<HostEntry> {
        let norm = normalize_folder_path(folder_path);
        let prefix = if norm.is_empty() {
            String::new()
        } else {
            format!("{norm}/")
        };
        let mut matched: Vec<HostEntry> = self
            .hosts
            .iter()
            .filter(|h| {
                let hf = normalize_folder_path(&h.folder);
                if norm.is_empty() {
                    hf.is_empty()
                } else {
                    hf.eq_ignore_ascii_case(&norm)
                        || hf
                            .to_ascii_lowercase()
                            .starts_with(&prefix.to_ascii_lowercase())
                }
            })
            .cloned()
            .collect();
        matched.sort_by(|a, b| {
            a.folder
                .to_ascii_lowercase()
                .cmp(&b.folder.to_ascii_lowercase())
                .then_with(|| {
                    a.name
                        .to_ascii_lowercase()
                        .cmp(&b.name.to_ascii_lowercase())
                })
        });
        matched
    }

    /// Moves saved host `host_id` into normalized `folder` (empty string for root),
    /// returning `true` if the host existed and its folder changed.
    pub fn move_host_to_folder(&mut self, host_id: &str, folder: &str) -> bool {
        let norm = normalize_folder_path(folder);
        if let Some(host) = self.hosts.iter_mut().find(|h| h.id == host_id)
            && host.folder != norm
        {
            host.folder = norm;
            return true;
        }
        false
    }

    /// Registers a read-only `.rdp` watch directory if not already present.
    pub fn add_watch_dir(&mut self, dir: &Path) -> bool {
        let cleaned = normalize_watch_path(dir);
        if cleaned.as_os_str().is_empty() {
            return false;
        }
        let key = path_dedup_key(&cleaned);
        if self
            .rdp_watch_dirs
            .iter()
            .any(|existing| path_dedup_key(existing) == key)
        {
            return false;
        }
        self.rdp_watch_dirs.push(cleaned);
        true
    }

    /// Unregisters a read-only `.rdp` watch directory (never touches files on disk).
    pub fn remove_watch_dir(&mut self, dir: &Path) -> bool {
        let key = path_dedup_key(dir);
        let before = self.rdp_watch_dirs.len();
        self.rdp_watch_dirs
            .retain(|existing| path_dedup_key(existing) != key);
        self.rdp_watch_dirs.len() != before
    }

    /// Returns sorted unique non-empty normalized folder paths across saved hosts.
    pub fn all_folders(&self) -> Vec<String> {
        let mut folders: Vec<String> = self
            .hosts
            .iter()
            .map(|h| normalize_folder_path(&h.folder))
            .filter(|f| !f.is_empty())
            .collect();
        folders.sort_by(|a, b| {
            a.to_ascii_lowercase()
                .cmp(&b.to_ascii_lowercase())
                .then_with(|| a.cmp(b))
        });
        folders.dedup();
        folders
    }

    /// Returns sorted unique tags across all saved hosts.
    pub fn all_tags(&self) -> Vec<String> {
        let mut by_lower: BTreeMap<String, String> = BTreeMap::new();
        for host in &self.hosts {
            for tag in &host.tags {
                let cleaned = tag.trim().trim_start_matches('#').trim();
                if !cleaned.is_empty() {
                    by_lower
                        .entry(cleaned.to_ascii_lowercase())
                        .or_insert_with(|| cleaned.to_owned());
                }
            }
        }
        by_lower.into_values().collect()
    }

    /// Filters hosts by case-insensitive multi-token substring across name, address,
    /// port, folder, username, domain, gateway, and tags (`#tag` matches tags explicitly).
    pub fn search<'a>(&'a self, query: &str) -> Vec<&'a HostEntry> {
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.is_empty() {
            return self.hosts.iter().collect();
        }
        self.hosts
            .iter()
            .filter(|h| host_matches_tokens(h, &tokens))
            .collect()
    }

    /// Builds a deterministic nested [`FolderNode`] tree filtered by `query` and optional `tag`.
    pub fn folder_tree(&self, query: &str, required_tag: Option<&str>) -> FolderNode {
        let req_tag_lower = required_tag
            .map(str::trim)
            .map(|t| t.trim_start_matches('#').to_ascii_lowercase())
            .filter(|t| !t.is_empty());

        let mut builder = FolderBuilder::default();
        for host in self.search(query) {
            if let Some(req) = &req_tag_lower
                && !host.tags.iter().any(|t| t.eq_ignore_ascii_case(req))
            {
                continue;
            }
            let norm_folder = normalize_folder_path(&host.folder);
            if norm_folder.is_empty() {
                builder.hosts.push(host.clone());
            } else {
                let mut cur = &mut builder;
                let mut prefix = String::new();
                for seg in norm_folder.split('/') {
                    if !prefix.is_empty() {
                        prefix.push('/');
                    }
                    prefix.push_str(seg);
                    let key = seg.to_ascii_lowercase();
                    cur = cur.children.entry(key).or_insert_with(|| FolderBuilder {
                        name: seg.to_owned(),
                        full_path: prefix.clone(),
                        children: BTreeMap::new(),
                        hosts: Vec::new(),
                    });
                }
                cur.hosts.push(host.clone());
            }
        }
        builder.finish()
    }
}

#[derive(Default)]
struct FolderBuilder {
    name: String,
    full_path: String,
    children: BTreeMap<String, Self>,
    hosts: Vec<HostEntry>,
}

impl FolderBuilder {
    fn finish(mut self) -> FolderNode {
        self.hosts.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.id.cmp(&b.id))
        });
        let children = self.children.into_values().map(Self::finish).collect();
        FolderNode {
            name: self.name,
            full_path: self.full_path,
            children,
            hosts: self.hosts,
        }
    }
}

fn host_matches_tokens(h: &HostEntry, tokens: &[String]) -> bool {
    tokens.iter().all(|tok| {
        if let Some(tag_q) = tok.strip_prefix('#') {
            return tag_q.is_empty()
                || h.tags
                    .iter()
                    .any(|t| t.to_ascii_lowercase().contains(tag_q));
        }
        h.name.to_ascii_lowercase().contains(tok)
            || h.address.to_ascii_lowercase().contains(tok)
            || h.endpoint().to_ascii_lowercase().contains(tok)
            || h.folder.to_ascii_lowercase().contains(tok)
            || h.username
                .as_deref()
                .is_some_and(|u| u.to_ascii_lowercase().contains(tok))
            || h.domain
                .as_deref()
                .is_some_and(|d| d.to_ascii_lowercase().contains(tok))
            || h.gateway
                .as_deref()
                .is_some_and(|g| g.to_ascii_lowercase().contains(tok))
            || h.tags.iter().any(|t| t.to_ascii_lowercase().contains(tok))
    })
}

fn normalize_watch_path(dir: &Path) -> PathBuf {
    let raw = dir.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return PathBuf::new();
    }
    // Preserve drive/filesystem root (`/` or `C:\`) while stripping redundant trailing separators.
    let without_trailing = trimmed.trim_end_matches(['/', '\\']);
    if without_trailing.is_empty() {
        return PathBuf::from(trimmed);
    }
    if without_trailing.len() == 2 && without_trailing.ends_with(':') {
        return PathBuf::from(format!("{without_trailing}\\"));
    }
    PathBuf::from(without_trailing)
}

fn path_dedup_key(path: &Path) -> String {
    let normalized = normalize_watch_path(path)
        .to_string_lossy()
        .replace('\\', "/");
    if cfg!(windows) {
        normalized.to_ascii_lowercase()
    } else {
        normalized
    }
}

fn dedup_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = Vec::<String>::new();
    let mut out = Vec::<PathBuf>::new();
    for p in paths {
        let cleaned = normalize_watch_path(&p);
        if cleaned.as_os_str().is_empty() {
            continue;
        }
        let key = path_dedup_key(&cleaned);
        if !seen.contains(&key) {
            seen.push(key);
            out.push(cleaned);
        }
    }
    out
}

/// Splits `host`, `host:port`, or `[ipv6]:port` into `(address, port)`.
pub fn split_host_port(input: &str, default_port: u16) -> Option<(String, u16)> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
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
            credential_id: None,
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
        assert_eq!(decoded.search("#win11 lab").len(), 1);
        assert_eq!(decoded.search("nonexistent").len(), 0);
    }

    #[test]
    fn quick_connect_rejects_whitespace_sentences() {
        assert!(HostEntry::from_quick_connect("not a hostname").is_none());
    }

    #[test]
    fn atomic_save_load_upsert_delete_and_nested_folder_tree() {
        let dir = std::env::temp_dir().join(format!(
            "rdptab_hosts_test_{}_{}",
            std::process::id(),
            TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let path = dir.join("hosts.toml");

        let mut lib = HostLibrary::load_from_file(&path).unwrap();
        assert_eq!(lib.schema_version, 1);
        assert_eq!(lib.hosts.len(), 0);

        let id1 = lib.upsert_host(HostEntry {
            id: String::new(),
            name: "DC-01".to_owned(),
            folder: " /Prod \\ Identity / ".to_owned(),
            address: "192.0.2.20".to_owned(),
            port: 3389,
            username: Some("ops".to_owned()),
            domain: Some("CORP".to_owned()),
            credential_id: None,
            gateway: Some("gw.example.invalid".to_owned()),
            auth: AuthMode::SspiSso,
            scale_mode: ScaleMode::FitResize,
            transport: TransportKind::Standard,
            clipboard: true,
            audio: false,
            shared_folders: vec![PathBuf::from("C:\\Transfer"), PathBuf::from("C:/Transfer/")],
            tags: vec!["#Core".to_owned(), "ad".to_owned(), "core".to_owned()],
        });
        let id2 = lib.upsert_host(HostEntry {
            id: String::new(),
            name: "Jumpbox".to_owned(),
            folder: String::new(),
            address: "192.0.2.21".to_owned(),
            port: 3390,
            username: None,
            domain: None,
            credential_id: None,
            gateway: None,
            auth: AuthMode::OsCredentialStore,
            scale_mode: ScaleMode::SmartScale,
            transport: TransportKind::Standard,
            clipboard: true,
            audio: true,
            shared_folders: vec![],
            tags: vec!["ops".to_owned()],
        });
        assert_eq!(id1, "dc-01");
        assert_eq!(id2, "jumpbox");
        assert!(lib.add_watch_dir(Path::new("C:\\RDPFiles\\")));
        assert!(!lib.add_watch_dir(Path::new("C:/RDPFiles")));

        lib.save_to_file_atomic(&path).unwrap();
        let reloaded = HostLibrary::load_from_file(&path).unwrap();
        assert_eq!(reloaded, lib);
        assert_eq!(reloaded.host_by_id(&id1).unwrap().folder, "Prod/Identity");
        assert_eq!(reloaded.host_by_id(&id1).unwrap().tags, vec!["Core", "ad"]);
        assert_eq!(reloaded.host_by_id(&id1).unwrap().shared_folders.len(), 1);
        assert_eq!(reloaded.all_folders(), vec!["Prod/Identity"]);
        assert_eq!(reloaded.all_tags(), vec!["ad", "Core", "ops"]);

        let tree = reloaded.folder_tree("", None);
        assert_eq!(tree.total_hosts(), 2);
        assert_eq!(tree.hosts.len(), 1);
        assert_eq!(tree.children.len(), 1);
        assert_eq!(tree.children[0].name, "Prod");
        assert_eq!(tree.children[0].children[0].name, "Identity");
        assert_eq!(tree.children[0].children[0].full_path, "Prod/Identity");
        assert_eq!(tree.children[0].children[0].hosts.len(), 1);

        let filtered_tree = reloaded.folder_tree("", Some("core"));
        assert_eq!(filtered_tree.total_hosts(), 1);
        assert_eq!(filtered_tree.hosts.len(), 0);

        // Overwrite atomically after removing one host and watch dir.
        let mut updated = reloaded;
        assert!(updated.remove_host(&id2).is_some());
        assert!(updated.remove_watch_dir(Path::new("C:/RDPFiles/")));
        updated.save_to_file_atomic(&path).unwrap();
        let reloaded2 = HostLibrary::load_from_file(&path).unwrap();
        assert_eq!(reloaded2.hosts.len(), 1);
        assert_eq!(reloaded2.rdp_watch_dirs.len(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reusable_credentials_round_trip_count_and_unlink_on_delete() {
        let mut lib = HostLibrary::default();
        let cred_id = lib.upsert_credential(CredentialEntry {
            id: String::new(),
            name: "Homelab Admin".to_owned(),
            username: "admin".to_owned(),
            domain: Some("LAB".to_owned()),
        });
        assert_eq!(cred_id, "homelab-admin");
        assert_eq!(
            lib.credential_by_id(&cred_id).unwrap().account_display(),
            "LAB\\admin"
        );

        let host_id = lib.upsert_host(HostEntry {
            id: String::new(),
            name: "Node-01".to_owned(),
            folder: String::new(),
            address: "192.0.2.50".to_owned(),
            port: 3389,
            username: None,
            domain: None,
            credential_id: Some(cred_id.clone()),
            gateway: None,
            auth: AuthMode::SspiSso,
            scale_mode: ScaleMode::FitResize,
            transport: TransportKind::Standard,
            clipboard: true,
            audio: true,
            shared_folders: vec![],
            tags: vec![],
        });
        assert_eq!(lib.hosts_using_credential(&cred_id), 1);
        assert_eq!(lib.search_credentials("lab").len(), 1);

        // Round-trip TOML and confirm zero password fields exist.
        let toml_text = lib.to_toml_string().unwrap();
        assert!(!toml_text.contains("password"));
        let decoded = HostLibrary::from_toml_str(&toml_text).unwrap();
        assert_eq!(decoded, lib);

        // Deleting a credential unlinks all referencing hosts cleanly.
        assert!(lib.remove_credential(&cred_id).is_some());
        assert_eq!(lib.hosts_using_credential(&cred_id), 0);
        assert_eq!(lib.host_by_id(&host_id).unwrap().credential_id, None);
    }
}
