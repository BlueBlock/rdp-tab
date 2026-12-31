//! Pure-Rust update feed parser, `SemVer` comparator, `SHA256SUMS` verifier,
//! and strict URL trust validator for opt-in `RDPTab` updates.
//!
//! `RDPTab` never phones home automatically in the background; update checks only
//! run when explicitly triggered by the user via `rdptab update` or the GUI
//! **Updates** dialog.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

/// Default GitHub Releases latest stable API endpoint for `RDPTab`.
pub const DEFAULT_RELEASES_LATEST_URL: &str =
    "https://api.github.com/repos/BlueBlock/rdp-tab/releases/latest";

/// Default GitHub Releases list API endpoint (used when pre-releases are included).
pub const DEFAULT_RELEASES_LIST_URL: &str =
    "https://api.github.com/repos/BlueBlock/rdp-tab/releases?per_page=15";

/// Human-facing GitHub Releases page fallback.
pub const DEFAULT_RELEASES_PAGE_URL: &str = "https://github.com/BlueBlock/rdp-tab/releases";

/// Parsed HTTP/HTTPS URL components for native OS HTTP requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHttpUrl {
    /// Whether the scheme is `https://`.
    pub is_https: bool,
    /// Target host (without brackets for IPv6).
    pub host: String,
    /// Target TCP port.
    pub port: u16,
    /// Path and optional query string starting with `/`.
    pub path_and_query: String,
}

/// Outcome category for an update check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStatusKind {
    /// Running version is equal to or newer than the latest available release.
    UpToDate,
    /// A strictly newer version is available.
    UpdateAvailable,
    /// Network, HTTP, or feed parsing failure.
    Error,
}

/// Structured update-check result returned by `rdptab update --json` and the GUI dialog.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    /// Overall check status.
    pub status: UpdateStatusKind,
    /// Normalized currently running version (without leading `v`).
    pub current_version: String,
    /// Latest discovered version (without leading `v`), if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    /// True when `latest_version` is strictly newer than `current_version`.
    pub update_available: bool,
    /// Whether the latest discovered release is a GitHub pre-release.
    pub is_prerelease: bool,
    /// Whether pre-releases were considered during this check.
    pub include_prereleases: bool,
    /// Validated GitHub Release HTML URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    /// Validated Windows `x86_64` `.msi` download URL, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msi_download_url: Option<String>,
    /// Sanitized `.msi` asset filename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msi_asset_name: Option<String>,
    /// Validated `SHA256SUMS` asset URL, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256sums_url: Option<String>,
    /// True when verified in-place Windows MSI self-update is available on this OS.
    #[serde(default)]
    pub self_update_supported: bool,
    /// Explanation when in-place self-update is unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_update_disabled_reason: Option<String>,
    /// Feed endpoint queried (GitHub API URL or local/SMB folder path).
    pub feed_url: String,
    /// Human-readable source label (`"GitHub Releases"` or `"Local / SMB Share"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
    /// First concise summary line from the release notes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes_summary: Option<String>,
    /// Full release notes text (capped at 16 KB) for scrollable display in the Updates modal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
    /// Local or UNC/SMB path to an installer `.msi` when checking a local/SMB update share.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_msi_path: Option<String>,
    /// Expected SHA-256 hex digest from a local/SMB `version.txt` stamp, if provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
    /// Raw `version.txt` build stamp content from a local/SMB share (written locally on install).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_stamp_text: Option<String>,
    /// ISO-8601 release publication timestamp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    /// Error message when `status == UpdateStatusKind::Error`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl UpdateCheckResult {
    /// Deterministic CLI exit code: `0` up-to-date, `1` update available, `2` error.
    pub const fn exit_code(&self) -> u8 {
        match self.status {
            UpdateStatusKind::UpToDate => 0,
            UpdateStatusKind::UpdateAvailable => 1,
            UpdateStatusKind::Error => 2,
        }
    }

    /// Constructs a non-fatal error result (offline, timeout, HTTP error, invalid JSON).
    pub fn error(
        current_version: &str,
        feed_url: &str,
        include_prereleases: bool,
        message: impl Into<String>,
    ) -> Self {
        Self {
            status: UpdateStatusKind::Error,
            current_version: normalize_version_str(current_version),
            latest_version: None,
            update_available: false,
            is_prerelease: false,
            include_prereleases,
            release_url: None,
            msi_download_url: None,
            msi_asset_name: None,
            sha256sums_url: None,
            self_update_supported: false,
            self_update_disabled_reason: None,
            feed_url: feed_url.to_owned(),
            source_label: None,
            notes_summary: None,
            release_notes: None,
            local_msi_path: None,
            expected_sha256: None,
            build_stamp_text: None,
            published_at: None,
            error: Some(message.into()),
        }
    }

    /// Returns `true` when the release provides a verified Windows `.msi` source
    /// (either GitHub `.msi` + `SHA256SUMS` or a local/SMB share `.msi`).
    pub const fn has_verified_msi_source(&self) -> bool {
        (self.msi_download_url.is_some()
            && self.msi_asset_name.is_some()
            && self.sha256sums_url.is_some())
            || (self.local_msi_path.is_some() && self.msi_asset_name.is_some())
    }
}

/// Parsed `key=value` build stamp (`version.txt`) used by local/SMB update shares.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildStamp {
    /// Semantic version (e.g. `0.1.0-rc.4`).
    pub version: Option<String>,
    /// Build timestamp or identifier (e.g. `2026-12-31T18:00:00Z`).
    pub built: Option<String>,
    /// Normalized lowercase 64-character SHA-256 hex digest of the installer file.
    pub sha256: Option<String>,
    /// Sanitized installer filename inside the share directory (e.g. `rdptab-setup.msi`).
    pub file: Option<String>,
}

/// Parses an OpenChamber/PiChamber-compatible `key=value` `version.txt` build stamp.
pub fn parse_build_stamp_text(text: &str) -> BuildStamp {
    let mut out = BuildStamp::default();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        if val.is_empty() {
            continue;
        }
        match key.as_str() {
            "version" => out.version = Some(normalize_version_str(val)),
            "built" => out.built = Some(val.to_owned()),
            "sha256" => out.sha256 = normalize_sha256_hex(val),
            "file" | "installer" => out.file = sanitize_msi_filename(val),
            _ => {}
        }
    }
    out
}

/// Returns `true` when `remote` and `local` build stamps represent the exact same build.
pub fn is_same_build_stamp(remote: &BuildStamp, local: &BuildStamp) -> bool {
    if let (Some(r_sha), Some(l_sha)) = (&remote.sha256, &local.sha256) {
        return r_sha == l_sha;
    }
    if remote.sha256.is_none()
        && let (Some(rv), Some(lv), Some(rb), Some(lb)) =
            (&remote.version, &local.version, &remote.built, &local.built)
    {
        return rv == lv && rb == lb;
    }
    false
}

/// Formats a human-readable build label from a [`BuildStamp`] (e.g. `0.1.0-rc.4 (2026-12-31)`).
pub fn format_build_stamp_version(stamp: &BuildStamp, fallback_version: &str) -> String {
    let base = stamp
        .version
        .as_deref()
        .filter(|s| !s.is_empty())
        .map_or_else(
            || normalize_version_str(fallback_version),
            ToOwned::to_owned,
        );
    if let Some(built) = stamp.built.as_deref().filter(|s| !s.is_empty()) {
        return format!("{base} ({built})");
    }
    if let Some(sha) = stamp.sha256.as_deref().filter(|s| s.len() >= 8) {
        return format!("{base} ({})", &sha[..8]);
    }
    base
}

/// Structured result returned by opt-in verified MSI installation (`rdptab update --install`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallUpdateResult {
    /// Version running prior to upgrade.
    pub installed_from_version: String,
    /// Target version being installed.
    pub target_version: String,
    /// Sanitized `.msi` filename.
    pub msi_asset_name: String,
    /// Validated `.msi` download URL.
    pub msi_download_url: String,
    /// Local path to the verified `.msi` file (absent on `--dry-run` or up-to-date).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub msi_path: Option<String>,
    /// Local path to the Windows Installer verbose log file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub msi_log_path: Option<String>,
    /// Expected/verified lowercase 64-char SHA-256 hex digest.
    pub sha256: String,
    /// True when `--dry-run` was requested.
    pub dry_run: bool,
    /// True when `msiexec` was launched and the caller should exit to release binaries.
    pub launched: bool,
    /// Human-readable status summary.
    pub message: String,
}

/// Returns `true` if `current_version` is itself a pre-release (e.g. `0.1.0-rc.1`),
/// or if the caller explicitly opted in to pre-releases.
pub fn should_include_prereleases(current_version: &str, explicit_prerelease: bool) -> bool {
    explicit_prerelease || parse_semver(current_version).is_some_and(|ver| ver.prerelease.is_some())
}

/// Resolves the GitHub Releases API URL to query based on whether pre-releases are included.
pub const fn default_feed_url(include_prereleases: bool) -> &'static str {
    if include_prereleases {
        DEFAULT_RELEASES_LIST_URL
    } else {
        DEFAULT_RELEASES_LATEST_URL
    }
}

/// Strictly validates an HTTPS URL for OS HTTP fetch or safe external browser navigation.
///
/// Rejects non-HTTPS schemes (`http:`, `javascript:`, `file:`, `ms-msdt:`, etc.), embedded
/// userinfo (`user:pass@host`), whitespace, quotes, and control characters.
pub fn validate_https_url(raw: &str) -> Result<ParsedHttpUrl, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return Err("URL is empty or exceeds 2048 characters".to_owned());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '"' || c == '\'')
    {
        return Err("URL contains invalid whitespace, quotes, or control characters".to_owned());
    }

    let Some(rest) = trimmed.strip_prefix("https://") else {
        return Err("only https:// URLs are permitted".to_owned());
    };

    let (authority, path_and_query) = match rest.find(['/', '?']) {
        Some(idx) => {
            let suffix = &rest[idx..];
            let pq = if suffix.starts_with('?') {
                format!("/{suffix}")
            } else {
                suffix.to_owned()
            };
            (&rest[..idx], pq)
        }
        None => (rest, "/".to_owned()),
    };

    if authority.is_empty() || authority.contains('@') {
        return Err("URL authority is empty or contains disallowed credentials".to_owned());
    }

    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let end = stripped
            .find(']')
            .ok_or_else(|| "malformed IPv6 host literal".to_owned())?;
        let host_part = &stripped[..end];
        let after = &stripped[end + 1..];
        let port = if let Some(p_str) = after.strip_prefix(':') {
            p_str
                .parse::<u16>()
                .map_err(|_| "invalid port number in URL".to_owned())?
        } else if after.is_empty() {
            443
        } else {
            return Err("unexpected characters after IPv6 literal".to_owned());
        };
        (host_part.to_owned(), port)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let port = p_str
            .parse::<u16>()
            .map_err(|_| "invalid port number in URL".to_owned())?;
        (h.to_owned(), port)
    } else {
        (authority.to_owned(), 443)
    };

    if host.is_empty() {
        return Err("URL host is empty".to_owned());
    }

    Ok(ParsedHttpUrl {
        is_https: true,
        host,
        port,
        path_and_query,
    })
}

/// Validates that a GitHub release asset or `SHA256SUMS` download URL is HTTPS and hosted
/// strictly on `github.com`, `api.github.com`, or `*.githubusercontent.com`.
pub fn validate_github_download_url(raw: &str) -> Result<ParsedHttpUrl, String> {
    let parsed = validate_https_url(raw)?;
    let host = parsed.host.to_ascii_lowercase();
    let allowed = host == "github.com"
        || host == "api.github.com"
        || host.ends_with(".githubusercontent.com");
    if !allowed {
        return Err(format!(
            "refused download host '{}' (not an allowed GitHub release host)",
            parsed.host
        ));
    }
    Ok(parsed)
}

/// Validates and normalizes a 64-character hexadecimal SHA-256 digest to lowercase.
pub fn normalize_sha256_hex(raw: &str) -> Option<String> {
    let clean = raw.trim();
    if clean.len() == 64 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(clean.to_ascii_lowercase())
    } else {
        None
    }
}

/// Sanitizes an `.msi` asset filename to prevent path traversal or shell metacharacters.
pub fn sanitize_msi_filename(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 160
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || !trimmed.to_ascii_lowercase().ends_with(".msi")
    {
        return None;
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Parses a standard `SHA256SUMS` file and extracts the 64-char lowercase hex hash matching
/// `asset_name` (matching basename case-insensitively and handling `*` binary-mode prefixes).
pub fn parse_sha256sums_for_asset(sums_text: &str, asset_name: &str) -> Option<String> {
    let target = asset_name.trim().to_ascii_lowercase();
    if target.is_empty() {
        return None;
    }

    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash_raw) = parts.next() else {
            continue;
        };
        let Some(file_raw) = parts.next() else {
            continue;
        };
        let Some(hash) = normalize_sha256_hex(hash_raw) else {
            continue;
        };
        let cleaned_name = file_raw
            .trim_start_matches('*')
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if cleaned_name == target {
            return Some(hash);
        }
    }
    None
}

/// Parses either a single GitHub Release JSON object (`/releases/latest`) or a GitHub Releases
/// JSON array (`/releases?per_page=...`), selecting the highest eligible `SemVer` release.
pub fn parse_github_releases_payload(
    body: &str,
    feed_url: &str,
    current_version: &str,
    include_prereleases: bool,
) -> Result<UpdateCheckResult, String> {
    let val: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("invalid update feed JSON: {e}"))?;

    match val {
        serde_json::Value::Object(obj) => {
            parse_single_release_object(&obj, feed_url, current_version, include_prereleases)
        }
        serde_json::Value::Array(items) => {
            let mut best: Option<(SemVer, UpdateCheckResult)> = None;
            for item in items {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                if obj.get("draft").and_then(serde_json::Value::as_bool) == Some(true) {
                    continue;
                }
                let is_pre =
                    obj.get("prerelease").and_then(serde_json::Value::as_bool) == Some(true);
                if is_pre && !include_prereleases {
                    continue;
                }
                let Ok(res) = parse_single_release_object(
                    obj,
                    feed_url,
                    current_version,
                    include_prereleases,
                ) else {
                    continue;
                };
                let Some(ver) = res.latest_version.as_deref().and_then(parse_semver) else {
                    continue;
                };
                if best.as_ref().is_none_or(|(cur_best, _)| ver > *cur_best) {
                    best = Some((ver, res));
                }
            }
            best.map(|(_, res)| res).ok_or_else(|| {
                if include_prereleases {
                    "no published releases found on GitHub".to_owned()
                } else {
                    "no published stable releases found on GitHub (try --prerelease)".to_owned()
                }
            })
        }
        _ => Err("update feed JSON must be a release object or array".to_owned()),
    }
}

fn parse_single_release_object(
    obj: &serde_json::Map<String, serde_json::Value>,
    feed_url: &str,
    current_version: &str,
    include_prereleases: bool,
) -> Result<UpdateCheckResult, String> {
    if obj.get("draft").and_then(serde_json::Value::as_bool) == Some(true) {
        return Err("latest feed entry is marked as draft".to_owned());
    }

    let is_prerelease = obj.get("prerelease").and_then(serde_json::Value::as_bool) == Some(true);
    let raw_ver = obj
        .get("tag_name")
        .or_else(|| obj.get("version"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "update feed JSON missing `tag_name`".to_owned())?;

    let _ = parse_semver(raw_ver)
        .ok_or_else(|| format!("update feed advertised invalid SemVer '{raw_ver}'"))?;
    let latest_version = normalize_version_str(raw_ver);

    let raw_release_url = obj
        .get("html_url")
        .or_else(|| obj.get("release_url"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_RELEASES_PAGE_URL);
    let _ = validate_github_download_url(raw_release_url)?;

    let raw_body = obj
        .get("body")
        .or_else(|| obj.get("notes_summary"))
        .and_then(serde_json::Value::as_str);
    let notes_summary = raw_body.and_then(extract_notes_summary);
    let release_notes = raw_body.and_then(sanitize_release_notes);

    let published_at = obj
        .get("published_at")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 64)
        .map(ToOwned::to_owned);

    let mut msi_download_url: Option<String> = None;
    let mut msi_asset_name: Option<String> = None;
    let mut sha256sums_url: Option<String> = None;

    if let Some(assets) = obj.get("assets").and_then(serde_json::Value::as_array) {
        for asset in assets {
            let Some(aobj) = asset.as_object() else {
                continue;
            };
            let Some(name) = aobj.get("name").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let Some(dl_url) = aobj
                .get("browser_download_url")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if validate_github_download_url(dl_url).is_err() {
                continue;
            }

            let lower = name.to_ascii_lowercase();
            if msi_download_url.is_none()
                && (lower.ends_with("-windows-x86_64.msi") || lower.ends_with("-x64.msi"))
                && let Some(safe_name) = sanitize_msi_filename(name)
            {
                msi_download_url = Some(dl_url.to_owned());
                msi_asset_name = Some(safe_name);
            } else if sha256sums_url.is_none() && name.eq_ignore_ascii_case("SHA256SUMS") {
                sha256sums_url = Some(dl_url.to_owned());
            }
        }
    }

    let update_available = is_newer_version(current_version, &latest_version);
    let mut res = UpdateCheckResult {
        status: if update_available {
            UpdateStatusKind::UpdateAvailable
        } else {
            UpdateStatusKind::UpToDate
        },
        current_version: normalize_version_str(current_version),
        latest_version: Some(latest_version),
        update_available,
        is_prerelease,
        include_prereleases,
        release_url: Some(raw_release_url.to_owned()),
        msi_download_url,
        msi_asset_name,
        sha256sums_url,
        self_update_supported: false,
        self_update_disabled_reason: None,
        feed_url: feed_url.to_owned(),
        source_label: Some("GitHub Releases".to_owned()),
        notes_summary,
        release_notes,
        local_msi_path: None,
        expected_sha256: None,
        build_stamp_text: None,
        published_at,
        error: None,
    };
    res.self_update_supported = res.has_verified_msi_source();
    Ok(res)
}

/// Strips leading `v`/`V` and surrounding whitespace from a version string.
pub fn normalize_version_str(raw: &str) -> String {
    raw.trim()
        .strip_prefix(['v', 'V'])
        .unwrap_or_else(|| raw.trim())
        .to_owned()
}

/// Structured `SemVer` triple with optional prerelease tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    /// Major version component.
    pub major: u64,
    /// Minor version component.
    pub minor: u64,
    /// Patch version component.
    pub patch: u64,
    /// Optional prerelease identifier (e.g. `rc.1`).
    pub prerelease: Option<String>,
}

fn cmp_prerelease(a: &str, b: &str) -> Ordering {
    let mut ai = a.split('.');
    let mut bi = b.split('.');
    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(sa), Some(sb)) => {
                let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => sa.cmp(sb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.prerelease, &other.prerelease) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => cmp_prerelease(a, b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Parses a `v?Major.Minor.Patch[-prerelease][+build]` version string.
pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let clean = normalize_version_str(raw);
    let without_build = clean.split('+').next()?;
    let (core, prerelease) = match without_build.split_once('-') {
        Some((c, pre)) if !pre.is_empty() => (c, Some(pre.to_owned())),
        Some(_) => return None,
        None => (without_build, None),
    };

    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next().map_or(Some(0), |p| p.parse::<u64>().ok())?;
    if parts.next().is_some() {
        return None;
    }

    Some(SemVer {
        major,
        minor,
        patch,
        prerelease,
    })
}

/// Returns `true` iff `latest` is strictly newer than `current` according to `SemVer` 2.0 ordering.
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

fn extract_notes_summary(raw: &str) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.trim().trim_start_matches('#').trim();
        if trimmed.is_empty() {
            continue;
        }
        let cleaned: String = trimmed
            .chars()
            .filter(|c| !c.is_control())
            .take(260)
            .collect();
        if !cleaned.is_empty() {
            return Some(cleaned);
        }
    }
    None
}

fn sanitize_release_notes(raw: &str) -> Option<String> {
    let normalized = raw.replace("\r\n", "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return None;
    }
    let cleaned: String = trimmed
        .chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .take(16_384)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_compares_build_stamps_for_local_share_updates() {
        let sha = "a".repeat(64);
        let stamp = parse_build_stamp_text(&format!(
            "# RDPTab custom build\nversion=v0.1.0-rc.4\nbuilt=2026-12-31T18:00:00Z\nsha256={}\nfile=rdptab-setup.msi\n",
            sha.to_uppercase()
        ));
        assert_eq!(stamp.version.as_deref(), Some("0.1.0-rc.4"));
        assert_eq!(stamp.built.as_deref(), Some("2026-12-31T18:00:00Z"));
        assert_eq!(stamp.sha256.as_deref(), Some(sha.as_str()));
        assert_eq!(stamp.file.as_deref(), Some("rdptab-setup.msi"));
        assert_eq!(
            format_build_stamp_version(&stamp, "0.1.0"),
            "0.1.0-rc.4 (2026-12-31T18:00:00Z)"
        );
        assert!(is_same_build_stamp(&stamp, &stamp));
        let mut different = stamp.clone();
        different.sha256 = Some("b".repeat(64));
        assert!(!is_same_build_stamp(&stamp, &different));
    }

    #[test]
    fn compares_semver_including_numeric_prerelease_segments() {
        assert!(is_newer_version("0.1.0-rc.1", "v0.1.0-rc.2"));
        assert!(is_newer_version("0.1.0-rc.2", "0.1.0-rc.10"));
        assert!(is_newer_version("0.1.0-rc.10", "0.1.0"));
        assert!(is_newer_version("0.1.0", "v0.1.1"));
        assert!(!is_newer_version("0.1.0", "0.1.0-rc.1"));
        assert!(!is_newer_version("0.1.0-rc.1", "v0.1.0-rc.1"));
        assert!(should_include_prereleases("0.1.0-rc.1", false));
        assert!(!should_include_prereleases("0.1.0", false));
        assert!(should_include_prereleases("0.1.0", true));
    }

    #[test]
    fn parses_github_releases_array_and_extracts_windows_msi_and_sha256sums() {
        let body = r###"[
            {
                "tag_name": "v0.1.0-rc.2",
                "prerelease": true,
                "draft": false,
                "html_url": "https://github.com/BlueBlock/rdp-tab/releases/tag/v0.1.0-rc.2",
                "published_at": "2026-12-31T12:00:00Z",
                "body": "## Highlights\nMulti-tab audio and clipboard arbitration.",
                "assets": [
                    {
                        "name": "rdptab-v0.1.0-rc.2-windows-x86_64.msi",
                        "browser_download_url": "https://github.com/BlueBlock/rdp-tab/releases/download/v0.1.0-rc.2/rdptab-v0.1.0-rc.2-windows-x86_64.msi"
                    },
                    {
                        "name": "SHA256SUMS",
                        "browser_download_url": "https://github.com/BlueBlock/rdp-tab/releases/download/v0.1.0-rc.2/SHA256SUMS"
                    }
                ]
            },
            {
                "tag_name": "v0.1.0-rc.1",
                "prerelease": true,
                "draft": false,
                "html_url": "https://github.com/BlueBlock/rdp-tab/releases/tag/v0.1.0-rc.1",
                "assets": []
            }
        ]"###;

        let res =
            parse_github_releases_payload(body, DEFAULT_RELEASES_LIST_URL, "0.1.0-rc.1", true)
                .expect("array parses");
        assert_eq!(res.status, UpdateStatusKind::UpdateAvailable);
        assert_eq!(res.exit_code(), 1);
        assert_eq!(res.latest_version.as_deref(), Some("0.1.0-rc.2"));
        assert!(res.is_prerelease);
        assert!(res.self_update_supported);
        assert_eq!(
            res.msi_asset_name.as_deref(),
            Some("rdptab-v0.1.0-rc.2-windows-x86_64.msi")
        );
        assert!(res.sha256sums_url.is_some());

        // Stable-only mode skips prereleases.
        let err = parse_github_releases_payload(body, DEFAULT_RELEASES_LIST_URL, "0.1.0", false)
            .unwrap_err();
        assert!(err.contains("stable"));
    }

    #[test]
    fn enforces_github_https_trust_boundary_and_filename_safety() {
        assert!(
            validate_github_download_url(
                "https://github.com/BlueBlock/rdp-tab/releases/download/v0.1.0/rdptab.msi"
            )
            .is_ok()
        );
        assert!(
            validate_github_download_url(
                "https://objects.githubusercontent.com/github-production-release-asset/foo"
            )
            .is_ok()
        );
        assert!(validate_github_download_url("http://github.com/BlueBlock/rdp-tab").is_err());
        assert!(validate_github_download_url("https://evil.example.invalid/rdptab.msi").is_err());
        assert!(validate_github_download_url("https://user:pass@github.com/a").is_err());
        assert!(validate_github_download_url("javascript:alert(1)").is_err());

        assert_eq!(
            sanitize_msi_filename("rdptab-v0.1.0-rc.1-windows-x86_64.msi").as_deref(),
            Some("rdptab-v0.1.0-rc.1-windows-x86_64.msi")
        );
        assert!(sanitize_msi_filename("../evil.msi").is_none());
        assert!(sanitize_msi_filename("rdptab.exe").is_none());
        assert!(sanitize_msi_filename("bad;name.msi").is_none());
    }

    #[test]
    fn parses_sha256sums_with_or_without_binary_star() {
        let hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let sums = format!(
            "# comment\n{hash} *rdptab-v0.1.0-rc.1-windows-x86_64.msi\n\
             ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff  rdptab-v0.1.0-rc.1-windows-x86_64.zip\n"
        );
        assert_eq!(
            parse_sha256sums_for_asset(&sums, "rdptab-v0.1.0-rc.1-windows-x86_64.msi").as_deref(),
            Some(hash)
        );
        assert!(parse_sha256sums_for_asset(&sums, "missing.msi").is_none());
    }
}
