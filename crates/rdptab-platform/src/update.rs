//! Native OS opt-in update check and SHA-256 verified Windows MSI installer launcher.
//!
//! - Zero automatic background phone-home: these functions are called ONLY when the user
//!   explicitly runs `rdptab update` or clicks **Updates** in the GUI.
//! - Windows uses native `WinHTTP` (OS proxy + Windows Trusted Root CA store, blocking
//!   HTTPS->HTTP redirect downgrades) and `sha2::Sha256` streaming verification before
//!   launching `msiexec.exe /i <msi> /qb /norestart /L*v <log>`.
//! - macOS and Linux check GitHub Releases via system `curl` (`--proto =https --tlsv1.2`)
//!   and direct the user to the verified GitHub Release page for `.dmg` / `.tar.gz` downloads.

use std::path::{Path, PathBuf};

use rdptab_core::{
    InstallUpdateResult, ParsedHttpUrl, UpdateCheckResult, UpdateStatusKind, default_feed_url,
    format_build_stamp_version, is_newer_version, is_same_build_stamp, normalize_version_str,
    parse_build_stamp_text, parse_github_releases_payload, parse_sha256sums_for_asset,
    sanitize_msi_filename, should_include_prereleases, validate_github_download_url,
    validate_https_url,
};

const MAX_RESPONSE_BYTES: usize = 512 * 1024;
#[cfg(windows)]
const MAX_MSI_BYTES: u64 = 128 * 1024 * 1024;

/// Streaming progress update emitted while downloading and verifying an installer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateDownloadProgress {
    /// Bytes downloaded or copied so far.
    pub downloaded_bytes: u64,
    /// Total expected payload size in bytes, when reported by the server or filesystem.
    pub total_bytes: Option<u64>,
    /// Human-readable phase label (for example `"Downloading"` or `"Verifying SHA-256"`).
    pub stage: &'static str,
}

impl UpdateDownloadProgress {
    /// Completion ratio in `0.0..=1.0`, if `total_bytes` is known and positive.
    #[allow(clippy::cast_precision_loss)]
    pub fn fraction(self) -> Option<f32> {
        let total = self.total_bytes.filter(|&t| t > 0)?;
        Some((self.downloaded_bytes as f32 / total as f32).clamp(0.0, 1.0))
    }
}

/// Verified installer staged in the local update cache, ready for one-click Restart to Update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedUpdate {
    /// Running version before upgrade.
    pub installed_from_version: String,
    /// Target version being installed.
    pub target_version: String,
    /// Sanitized `.msi` filename.
    pub asset_name: String,
    /// Original download URL or local/SMB share source path.
    pub source_location: String,
    /// Verified staged `.msi` path in `%LOCALAPPDATA%\RDPTab\updates`.
    pub msi_path: PathBuf,
    /// Windows Installer verbose log output path.
    pub msi_log_path: PathBuf,
    /// Verified lowercase 64-character SHA-256 hex digest.
    pub sha256: String,
    /// Optional `version.txt` build stamp from a local/SMB update share.
    pub build_stamp_text: Option<String>,
}

/// Resolves the optional user-configured local or UNC/SMB update share directory.
///
/// Precedence: `RDPTAB_UPDATE_DIR` environment variable, then persisted GUI preference.
/// Returns `None` unless explicitly configured by the user.
pub fn resolve_effective_update_dir(configured_dir: Option<&str>) -> Option<PathBuf> {
    if let Some(env_dir) = std::env::var_os("RDPTAB_UPDATE_DIR").filter(|v| !v.is_empty()) {
        let s = env_dir.to_string_lossy();
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    configured_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Checks either a user-configured local/SMB update share (`version.txt` + `.msi`)
/// or GitHub Releases when `custom_update_dir` is `None`.
pub fn check_for_updates_with_source(
    current_version: &str,
    include_prereleases: bool,
    custom_update_dir: Option<&Path>,
) -> UpdateCheckResult {
    if let Some(dir) = custom_update_dir {
        return check_local_share_updates(current_version, include_prereleases, dir);
    }
    check_for_updates(current_version, include_prereleases)
}

fn local_build_stamp_path() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return PathBuf::from(local)
                .join("RDPTab")
                .join("installed-build.txt");
        }
    }
    crate::env::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("installed-build.txt")
}

fn find_share_msi_path(share_dir: &Path, stamp_file: Option<&str>) -> Option<(PathBuf, String)> {
    if let Some(name) = stamp_file.and_then(sanitize_msi_filename) {
        let candidate = share_dir.join(&name);
        if candidate.is_file() {
            return Some((candidate, name));
        }
    }
    let default_setup = share_dir.join("rdptab-setup.msi");
    if default_setup.is_file() {
        return Some((default_setup, "rdptab-setup.msi".to_owned()));
    }
    let entries = std::fs::read_dir(share_dir).ok()?;
    let mut best: Option<(std::time::SystemTime, PathBuf, String)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.to_ascii_lowercase().starts_with("rdptab") {
            continue;
        }
        let Some(safe) = sanitize_msi_filename(&name) else {
            continue;
        };
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(t, _, _)| mtime > *t) {
            best = Some((mtime, path, safe));
        }
    }
    best.map(|(_, path, name)| (path, name))
}

fn check_local_share_updates(
    current_version: &str,
    include_prereleases: bool,
    share_dir: &Path,
) -> UpdateCheckResult {
    let feed_str = share_dir.display().to_string();
    let stamp_path = share_dir.join("version.txt");
    let raw_stamp = match std::fs::read_to_string(&stamp_path) {
        Ok(text) => text,
        Err(err) => {
            return UpdateCheckResult::error(
                current_version,
                &feed_str,
                include_prereleases,
                format!("Unable to read {}: {err}", stamp_path.display()),
            );
        }
    };
    let remote_stamp = parse_build_stamp_text(&raw_stamp);
    let Some((msi_path, asset_name)) = find_share_msi_path(share_dir, remote_stamp.file.as_deref())
    else {
        return UpdateCheckResult::error(
            current_version,
            &feed_str,
            include_prereleases,
            format!("No RDPTab .msi installer found in {}", share_dir.display()),
        );
    };

    let local_stamp = std::fs::read_to_string(local_build_stamp_path())
        .ok()
        .map(|text| parse_build_stamp_text(&text))
        .unwrap_or_default();

    let update_available = if remote_stamp.sha256.is_some() || remote_stamp.built.is_some() {
        !is_same_build_stamp(&remote_stamp, &local_stamp)
    } else if let Some(remote_ver) = remote_stamp.version.as_deref() {
        is_newer_version(current_version, remote_ver)
    } else {
        false
    };

    let latest_label = format_build_stamp_version(&remote_stamp, current_version);
    let current_label = if local_stamp.built.is_some() || local_stamp.sha256.is_some() {
        format_build_stamp_version(&local_stamp, current_version)
    } else {
        normalize_version_str(current_version)
    };

    let notes_from_file = std::fs::read_to_string(share_dir.join("RELEASE_NOTES.md"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let mut built_notes = vec![
        "Custom build available from configured local / network share.".to_owned(),
        format!("- Share: {}", share_dir.display()),
        format!("- Installer: {asset_name}"),
    ];
    if let Some(built) = &remote_stamp.built {
        built_notes.push(format!("- Built: {built}"));
    }
    if let Some(sha) = &remote_stamp.sha256 {
        built_notes.push(format!("- SHA-256: {}", &sha[..12.min(sha.len())]));
    }
    let full_notes = notes_from_file.unwrap_or_else(|| built_notes.join("\n"));

    let mut res = UpdateCheckResult {
        status: if update_available {
            UpdateStatusKind::UpdateAvailable
        } else {
            UpdateStatusKind::UpToDate
        },
        current_version: current_label,
        latest_version: Some(latest_label),
        update_available,
        is_prerelease: remote_stamp
            .version
            .as_deref()
            .is_some_and(|v| v.contains('-')),
        include_prereleases,
        release_url: None,
        msi_download_url: None,
        msi_asset_name: Some(asset_name),
        sha256sums_url: None,
        self_update_supported: false,
        self_update_disabled_reason: None,
        feed_url: feed_str,
        source_label: Some("Local / SMB Share".to_owned()),
        notes_summary: Some(format!("Share build from {}", share_dir.display())),
        release_notes: Some(full_notes),
        local_msi_path: Some(msi_path.display().to_string()),
        expected_sha256: remote_stamp.sha256,
        build_stamp_text: Some(raw_stamp),
        published_at: remote_stamp.built,
        error: None,
    };
    apply_platform_self_update_capability(&mut res);
    res
}

/// Stage 1 of the OpenChamber/PiChamber-style two-step desktop update flow:
/// downloads (or copies from a local/SMB share) the `.msi` with live progress callbacks,
/// verifies its `SHA-256` digest, and stages it locally without interrupting open sessions.
pub fn stage_update(
    check: &UpdateCheckResult,
    on_progress: impl FnMut(UpdateDownloadProgress),
) -> Result<StagedUpdate, String> {
    if !check.update_available {
        return Err("RDPTab is already up to date.".to_owned());
    }
    if !check.self_update_supported {
        return Err(check
            .self_update_disabled_reason
            .clone()
            .unwrap_or_else(|| "In-place MSI updates are only supported on Windows.".to_owned()));
    }

    let target_version = check
        .latest_version
        .clone()
        .ok_or_else(|| "Update check did not report a target version.".to_owned())?;
    let raw_name = check
        .msi_asset_name
        .clone()
        .ok_or_else(|| "Update check did not include an MSI filename.".to_owned())?;
    let asset_name = sanitize_msi_filename(&raw_name)
        .ok_or_else(|| format!("Refused unsafe MSI filename '{raw_name}'."))?;

    #[cfg(windows)]
    {
        if let Some(local_src) = check.local_msi_path.as_deref() {
            return win_update::stage_local_share_msi(
                &check.current_version,
                &target_version,
                &asset_name,
                Path::new(local_src),
                check.expected_sha256.as_deref(),
                check.build_stamp_text.clone(),
                on_progress,
            );
        }

        let msi_url = check
            .msi_download_url
            .clone()
            .ok_or_else(|| "Release feed did not include a Windows x86_64 MSI URL.".to_owned())?;
        let sums_url = check
            .sha256sums_url
            .clone()
            .ok_or_else(|| "Release feed did not include a SHA256SUMS asset.".to_owned())?;
        let parsed_msi = validate_github_download_url(&msi_url)?;
        let parsed_sums = validate_github_download_url(&sums_url)?;
        let sums_text = os_https_get(&parsed_sums, &check.current_version, false)?;
        let expected_sha256 =
            parse_sha256sums_for_asset(&sums_text, &asset_name).ok_or_else(|| {
                format!("SHA256SUMS did not contain a valid SHA-256 entry for {asset_name}.")
            })?;
        win_update::stage_remote_msi(
            &check.current_version,
            &target_version,
            &asset_name,
            &msi_url,
            &parsed_msi,
            &expected_sha256,
            on_progress,
        )
    }

    #[cfg(not(windows))]
    {
        let _ = (target_version, asset_name, on_progress);
        Err("In-place MSI staging is only supported on Windows.".to_owned())
    }
}

/// Stage 2 of the two-step desktop update flow: launches the already-verified staged MSI
/// installer detached so the GUI can shut down cleanly and automatically reopen after install.
pub fn launch_staged_update(
    staged: &StagedUpdate,
    relaunch_gui: bool,
) -> Result<InstallUpdateResult, String> {
    #[cfg(windows)]
    {
        win_update::launch_staged_msi(staged, relaunch_gui)
    }
    #[cfg(not(windows))]
    {
        let _ = (staged, relaunch_gui);
        Err("In-place MSI installation is only supported on Windows.".to_owned())
    }
}

/// Checks GitHub Releases for a newer version of `RDPTab`.
///
/// Pre-releases are automatically included when `current_version` is itself a pre-release
/// (for example `0.1.0-rc.1`) or when `include_prereleases` is `true`.
pub fn check_for_updates(current_version: &str, include_prereleases: bool) -> UpdateCheckResult {
    let effective_pre = should_include_prereleases(current_version, include_prereleases);
    let feed_url = default_feed_url(effective_pre);

    let parsed = match validate_github_download_url(feed_url) {
        Ok(u) => u,
        Err(err) => {
            return UpdateCheckResult::error(
                current_version,
                feed_url,
                effective_pre,
                format!("Invalid update feed URL: {err}"),
            );
        }
    };

    let body = match os_https_get(&parsed, current_version, true) {
        Ok(text) => text,
        Err(err) => {
            return UpdateCheckResult::error(current_version, feed_url, effective_pre, err);
        }
    };

    match parse_github_releases_payload(&body, feed_url, current_version, effective_pre) {
        Ok(mut result) => {
            apply_platform_self_update_capability(&mut result);
            result
        }
        Err(err) => UpdateCheckResult::error(current_version, feed_url, effective_pre, err),
    }
}

/// Downloads the latest Windows `.msi`, verifies its SHA-256 digest against the release's
/// `SHA256SUMS` asset, and launches `msiexec.exe` detached so `rdptab.exe` can exit cleanly.
///
/// When `dry_run` is `true`, validates release availability, download URL trust, and expected
/// `SHA256SUMS` entry without downloading the `.msi` or invoking `msiexec.exe`.
pub fn install_update(
    current_version: &str,
    include_prereleases: bool,
    dry_run: bool,
    relaunch_gui: bool,
) -> Result<InstallUpdateResult, String> {
    let check = check_for_updates(current_version, include_prereleases);
    match check.status {
        UpdateStatusKind::Error => {
            return Err(check
                .error
                .unwrap_or_else(|| "Unable to check GitHub Releases.".to_owned()));
        }
        UpdateStatusKind::UpToDate => {
            let latest = check
                .latest_version
                .clone()
                .unwrap_or_else(|| check.current_version.clone());
            return Ok(InstallUpdateResult {
                installed_from_version: check.current_version.clone(),
                target_version: latest.clone(),
                msi_asset_name: check.msi_asset_name.unwrap_or_default(),
                msi_download_url: check.msi_download_url.unwrap_or_default(),
                msi_path: None,
                msi_log_path: None,
                sha256: String::new(),
                dry_run,
                launched: false,
                message: format!(
                    "RDPTab v{} is already up to date (latest: v{latest}).",
                    check.current_version
                ),
            });
        }
        UpdateStatusKind::UpdateAvailable => {}
    }

    if !check.self_update_supported {
        return Err(check.self_update_disabled_reason.unwrap_or_else(|| {
            "In-place MSI self-update is only supported on Windows when both an x86_64 MSI and SHA256SUMS are published.".to_owned()
        }));
    }

    let target_version = check
        .latest_version
        .clone()
        .ok_or_else(|| "Release feed did not report a target version.".to_owned())?;
    let msi_url = check
        .msi_download_url
        .clone()
        .ok_or_else(|| "Release feed did not include a Windows x86_64 MSI URL.".to_owned())?;
    let raw_name = check
        .msi_asset_name
        .clone()
        .ok_or_else(|| "Release feed did not include a valid MSI filename.".to_owned())?;
    let asset_name = sanitize_msi_filename(&raw_name)
        .ok_or_else(|| format!("Refused unsafe MSI filename '{raw_name}'."))?;
    let sums_url = check
        .sha256sums_url
        .clone()
        .ok_or_else(|| "Release feed did not include a SHA256SUMS asset.".to_owned())?;

    let parsed_msi = validate_github_download_url(&msi_url)?;
    let parsed_sums = validate_github_download_url(&sums_url)?;
    let sums_text = os_https_get(&parsed_sums, current_version, false)?;
    let expected_sha256 = parse_sha256sums_for_asset(&sums_text, &asset_name).ok_or_else(|| {
        format!("SHA256SUMS did not contain a valid SHA-256 entry for {asset_name}.")
    })?;

    if dry_run {
        return Ok(InstallUpdateResult {
            installed_from_version: check.current_version,
            target_version: target_version.clone(),
            msi_asset_name: asset_name,
            msi_download_url: msi_url,
            msi_path: None,
            msi_log_path: None,
            sha256: expected_sha256,
            dry_run: true,
            launched: false,
            message: format!(
                "Dry run: verified v{target_version} MSI metadata and SHA256SUMS entry; ready to download and run msiexec."
            ),
        });
    }

    #[cfg(windows)]
    {
        win_update::download_verify_and_launch_msi(
            &check.current_version,
            &target_version,
            &asset_name,
            &msi_url,
            &parsed_msi,
            &expected_sha256,
            relaunch_gui,
        )
    }

    #[cfg(not(windows))]
    {
        let _ = (parsed_msi, relaunch_gui);
        Err(format!(
            "Automatic MSI installation is Windows-only. Download v{target_version} from {}.",
            check
                .release_url
                .as_deref()
                .unwrap_or(rdptab_core::DEFAULT_RELEASES_PAGE_URL)
        ))
    }
}

/// Safely opens a validated `https://` release URL in the user's default browser.
pub fn open_release_url(url: &str) -> Result<(), String> {
    let _ = validate_https_url(url)?;
    let clean = url.trim();

    #[cfg(windows)]
    {
        win_update::shell_open_url(clean)
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(clean)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("failed to launch browser via `open`: {e}"))
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(clean)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("failed to launch browser via `xdg-open`: {e}"))
    }
}

fn apply_platform_self_update_capability(res: &mut UpdateCheckResult) {
    #[cfg(not(windows))]
    {
        res.self_update_supported = false;
        res.self_update_disabled_reason = Some(
            "In-place MSI updates are Windows-only; download the release archive from GitHub Releases."
                .to_owned(),
        );
    }

    #[cfg(windows)]
    {
        if res.has_verified_msi_source() {
            res.self_update_supported = true;
            res.self_update_disabled_reason = None;
        } else {
            res.self_update_supported = false;
            res.self_update_disabled_reason = Some(
                "This release does not include both a Windows x86_64 MSI and a SHA256SUMS file."
                    .to_owned(),
            );
        }
    }
}

fn os_https_get(
    url: &ParsedHttpUrl,
    current_version: &str,
    accept_json: bool,
) -> Result<String, String> {
    #[cfg(windows)]
    {
        win_update::winhttp_get(url, current_version, accept_json)
    }
    #[cfg(not(windows))]
    {
        nix_curl_get(url, current_version, accept_json)
    }
}

#[cfg(not(windows))]
fn nix_curl_get(
    url: &ParsedHttpUrl,
    current_version: &str,
    accept_json: bool,
) -> Result<String, String> {
    let full_url = if url.port == 443 {
        format!("https://{}{}", url.host, url.path_and_query)
    } else {
        format!("https://{}:{}{}", url.host, url.port, url.path_and_query)
    };
    let mut cmd = std::process::Command::new("curl");
    cmd.args([
        "--proto",
        "=https",
        "--tlsv1.2",
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--max-time",
        "10",
        "--max-filesize",
        &MAX_RESPONSE_BYTES.to_string(),
        "-A",
        &format!("RDPTab/{current_version}"),
    ]);
    if accept_json {
        cmd.args(["-H", "Accept: application/vnd.github+json"]);
    }
    cmd.arg(&full_url);

    let output = cmd
        .output()
        .map_err(|e| format!("failed to invoke `curl`: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            format!("curl exited with status {}", output.status)
        } else {
            stderr
        });
    }
    if output.stdout.len() > MAX_RESPONSE_BYTES {
        return Err("update feed response exceeded 512 KB safety limit".to_owned());
    }
    String::from_utf8(output.stdout)
        .map_err(|e| format!("update response was not valid UTF-8: {e}"))
}

#[cfg(windows)]
mod win_update {
    use std::ffi::{OsStr, c_void};
    use std::fmt::Write as _;
    use std::fs::{self, File};
    use std::io::{Read as _, Write as _};
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::process::CommandExt as _;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, Instant};

    use sha2::{Digest as _, Sha256};
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_FLAG_SECURE,
        WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
        WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
        WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
        WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
        WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
    };
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::PCWSTR;

    use super::{
        InstallUpdateResult, MAX_MSI_BYTES, MAX_RESPONSE_BYTES, ParsedHttpUrl, StagedUpdate,
        UpdateDownloadProgress, local_build_stamp_path,
    };

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn system32_exe(rel: &str) -> PathBuf {
        let root = std::env::var_os("SystemRoot")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        root.join("System32").join(rel)
    }

    fn updates_cache_dir() -> PathBuf {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return PathBuf::from(local).join("RDPTab").join("updates");
        }
        std::env::temp_dir().join("RDPTab-updates")
    }

    struct WinHttpHandle(*mut c_void);

    impl Drop for WinHttpHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Valid WinHTTP handle opened by `WinHttpOpen*` / `WinHttpConnect`.
                let _ = unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }

    fn winhttp_open_request(
        url: &ParsedHttpUrl,
        current_version: &str,
        accept_json: bool,
        timeouts_ms: (i32, i32, i32, i32),
    ) -> Result<(WinHttpHandle, WinHttpHandle, WinHttpHandle), String> {
        let ua = to_wide_null(&format!("RDPTab/{current_version}"));
        // SAFETY: `ua` is NUL-terminated UTF-16; returned handle is owned by `WinHttpHandle`.
        let session_raw = unsafe {
            WinHttpOpen(
                PCWSTR(ua.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
        if session_raw.is_null() {
            return Err("WinHttpOpen failed".to_owned());
        }
        let session = WinHttpHandle(session_raw);

        // SAFETY: Valid session handle with finite timeout values.
        let _ = unsafe {
            WinHttpSetTimeouts(
                session.0,
                timeouts_ms.0,
                timeouts_ms.1,
                timeouts_ms.2,
                timeouts_ms.3,
            )
        };

        let host_w = to_wide_null(&url.host);
        // SAFETY: Valid session handle and NUL-terminated host string.
        let connect_raw =
            unsafe { WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), url.port, 0) };
        if connect_raw.is_null() {
            return Err(format!("WinHttpConnect failed for {}", url.host));
        }
        let connect = WinHttpHandle(connect_raw);

        let verb_w = to_wide_null("GET");
        let path_w = to_wide_null(&url.path_and_query);
        // SAFETY: Valid connection handle and NUL-terminated verb/path strings.
        let req_raw = unsafe {
            WinHttpOpenRequest(
                connect.0,
                PCWSTR(verb_w.as_ptr()),
                PCWSTR(path_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        };
        if req_raw.is_null() {
            return Err("WinHttpOpenRequest failed".to_owned());
        }
        let request = WinHttpHandle(req_raw);

        // Explicitly block HTTPS -> HTTP redirect downgrades.
        let redir_policy = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP.to_ne_bytes();
        // SAFETY: `redir_policy` is a valid 4-byte DWORD option buffer for `request.0`.
        let _ = unsafe {
            WinHttpSetOption(
                Some(request.0.cast_const()),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&redir_policy),
            )
        };

        if accept_json {
            let accept_hdr = "Accept: application/vnd.github+json, application/json\r\n";
            let accept_w: Vec<u16> = accept_hdr.encode_utf16().collect();
            // SAFETY: Valid request handle and UTF-16 header slice.
            let _ =
                unsafe { WinHttpAddRequestHeaders(request.0, &accept_w, WINHTTP_ADDREQ_FLAG_ADD) };
        }

        // SAFETY: Valid request handle with no body payload.
        unsafe { WinHttpSendRequest(request.0, None, None, 0, 0, 0) }
            .map_err(|e| format!("unable to reach {}: {e}", url.host))?;
        // SAFETY: Follows successful `WinHttpSendRequest`.
        unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) }
            .map_err(|e| format!("no response from {}: {e}", url.host))?;

        let mut status_code = 0u32;
        let mut status_len = u32::try_from(std::mem::size_of::<u32>()).unwrap_or(4);
        // SAFETY: `status_code` is an aligned `u32` matching `status_len`.
        unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&raw mut status_code).cast()),
                &raw mut status_len,
                std::ptr::null_mut(),
            )
        }
        .map_err(|e| format!("failed reading HTTP status: {e}"))?;

        if status_code != 200 {
            return Err(format!("update server returned HTTP {status_code}"));
        }

        Ok((session, connect, request))
    }

    pub fn winhttp_get(
        url: &ParsedHttpUrl,
        current_version: &str,
        accept_json: bool,
    ) -> Result<String, String> {
        let (_session, _connect, request) = winhttp_open_request(
            url,
            current_version,
            accept_json,
            (4_000, 5_000, 5_000, 8_000),
        )?;

        let mut body = Vec::new();
        loop {
            let mut avail = 0u32;
            // SAFETY: Valid received WinHTTP request handle.
            unsafe { WinHttpQueryDataAvailable(request.0, &raw mut avail) }
                .map_err(|e| format!("WinHttpQueryDataAvailable failed: {e}"))?;
            if avail == 0 {
                break;
            }
            let to_read = usize::try_from(avail).unwrap_or(0);
            if body.len().saturating_add(to_read) > MAX_RESPONSE_BYTES {
                return Err("update feed response exceeded 512 KB safety limit".to_owned());
            }
            let mut chunk = vec![0u8; to_read];
            let mut read = 0u32;
            // SAFETY: `chunk` has length `avail`; `read` receives bytes written.
            unsafe { WinHttpReadData(request.0, chunk.as_mut_ptr().cast(), avail, &raw mut read) }
                .map_err(|e| format!("WinHttpReadData failed: {e}"))?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read as usize]);
        }

        String::from_utf8(body).map_err(|e| format!("update response was not valid UTF-8: {e}"))
    }

    fn winhttp_content_length(request: *mut c_void) -> Option<u64> {
        let mut len_buf = [0u16; 32];
        let mut byte_len = u32::try_from(std::mem::size_of_val(&len_buf)).unwrap_or(64);
        // SAFETY: `len_buf` is a writable UTF-16 buffer matching `byte_len`.
        let ok = unsafe {
            WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_CONTENT_LENGTH,
                PCWSTR::null(),
                Some(len_buf.as_mut_ptr().cast()),
                &raw mut byte_len,
                std::ptr::null_mut(),
            )
        };
        if ok.is_err() || byte_len == 0 {
            return None;
        }
        let units = (byte_len as usize) / 2;
        let text = String::from_utf16_lossy(&len_buf[..units.min(len_buf.len())]);
        text.trim_matches('\0').trim().parse::<u64>().ok()
    }

    fn winhttp_download_and_sha256(
        url: &ParsedHttpUrl,
        current_version: &str,
        dest_path: &Path,
        mut on_progress: impl FnMut(UpdateDownloadProgress),
    ) -> Result<String, String> {
        let (_session, _connect, request) =
            winhttp_open_request(url, current_version, false, (5_000, 10_000, 10_000, 60_000))?;
        let total_expected = winhttp_content_length(request.0);
        on_progress(UpdateDownloadProgress {
            downloaded_bytes: 0,
            total_bytes: total_expected,
            stage: "Downloading",
        });

        let mut file = File::create(dest_path)
            .map_err(|e| format!("failed to create {}: {e}", dest_path.display()))?;
        let mut hasher = Sha256::new();
        let mut total_bytes = 0u64;
        let mut buf = vec![0u8; 64 * 1024];
        let mut last_report = Instant::now();

        loop {
            let mut read = 0u32;
            let buf_len = u32::try_from(buf.len()).unwrap_or(65_536);
            // SAFETY: `buf` has length `buf_len`; `read` receives bytes written.
            unsafe { WinHttpReadData(request.0, buf.as_mut_ptr().cast(), buf_len, &raw mut read) }
                .map_err(|e| format!("WinHttpReadData failed during MSI download: {e}"))?;
            if read == 0 {
                break;
            }
            let n = read as usize;
            total_bytes = total_bytes.saturating_add(u64::from(read));
            if total_bytes > MAX_MSI_BYTES {
                return Err("MSI download exceeded 128 MB safety limit".to_owned());
            }
            file.write_all(&buf[..n])
                .map_err(|e| format!("failed writing {}: {e}", dest_path.display()))?;
            hasher.update(&buf[..n]);
            if last_report.elapsed() >= Duration::from_millis(80) {
                last_report = Instant::now();
                on_progress(UpdateDownloadProgress {
                    downloaded_bytes: total_bytes,
                    total_bytes: total_expected,
                    stage: "Downloading",
                });
            }
        }

        file.flush()
            .map_err(|e| format!("failed flushing {}: {e}", dest_path.display()))?;
        if total_bytes == 0 {
            return Err("downloaded MSI was empty (0 bytes)".to_owned());
        }

        on_progress(UpdateDownloadProgress {
            downloaded_bytes: total_bytes,
            total_bytes: total_expected.or(Some(total_bytes)),
            stage: "Verifying SHA-256",
        });

        let digest = hasher.finalize();
        let mut hex = String::with_capacity(64);
        for byte in digest {
            let _ = write!(hex, "{byte:02x}");
        }
        Ok(hex)
    }

    fn copy_file_with_sha256(
        src_path: &Path,
        dest_path: &Path,
        mut on_progress: impl FnMut(UpdateDownloadProgress),
    ) -> Result<String, String> {
        let total_expected = fs::metadata(src_path).ok().map(|m| m.len());
        on_progress(UpdateDownloadProgress {
            downloaded_bytes: 0,
            total_bytes: total_expected,
            stage: "Downloading",
        });

        let mut reader = File::open(src_path)
            .map_err(|e| format!("failed to open {}: {e}", src_path.display()))?;
        let mut writer = File::create(dest_path)
            .map_err(|e| format!("failed to create {}: {e}", dest_path.display()))?;
        let mut hasher = Sha256::new();
        let mut total_bytes = 0u64;
        let mut buf = vec![0u8; 64 * 1024];
        let mut last_report = Instant::now();

        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| format!("failed reading {}: {e}", src_path.display()))?;
            if n == 0 {
                break;
            }
            total_bytes = total_bytes.saturating_add(n as u64);
            if total_bytes > MAX_MSI_BYTES {
                return Err("MSI file exceeded 128 MB safety limit".to_owned());
            }
            writer
                .write_all(&buf[..n])
                .map_err(|e| format!("failed writing {}: {e}", dest_path.display()))?;
            hasher.update(&buf[..n]);
            if last_report.elapsed() >= Duration::from_millis(80) {
                last_report = Instant::now();
                on_progress(UpdateDownloadProgress {
                    downloaded_bytes: total_bytes,
                    total_bytes: total_expected,
                    stage: "Downloading",
                });
            }
        }
        writer
            .flush()
            .map_err(|e| format!("failed flushing {}: {e}", dest_path.display()))?;
        if total_bytes == 0 {
            return Err("copied MSI was empty (0 bytes)".to_owned());
        }

        on_progress(UpdateDownloadProgress {
            downloaded_bytes: total_bytes,
            total_bytes: total_expected.or(Some(total_bytes)),
            stage: "Verifying SHA-256",
        });

        let digest = hasher.finalize();
        let mut hex = String::with_capacity(64);
        for byte in digest {
            let _ = write!(hex, "{byte:02x}");
        }
        Ok(hex)
    }

    fn strip_zone_identifier(path: &Path) {
        let ads = format!("{}:Zone.Identifier", path.display());
        let _ = fs::remove_file(ads);
    }

    pub fn stage_remote_msi(
        current_version: &str,
        target_version: &str,
        asset_name: &str,
        msi_url: &str,
        parsed_msi: &ParsedHttpUrl,
        expected_sha256: &str,
        on_progress: impl FnMut(UpdateDownloadProgress),
    ) -> Result<StagedUpdate, String> {
        let updates_dir = updates_cache_dir();
        fs::create_dir_all(&updates_dir)
            .map_err(|e| format!("failed to create {}: {e}", updates_dir.display()))?;

        let tmp_path = updates_dir.join(format!("{asset_name}.download"));
        let final_path = updates_dir.join(asset_name);
        let _ = fs::remove_file(&tmp_path);

        let computed_sha256 = match winhttp_download_and_sha256(
            parsed_msi,
            current_version,
            &tmp_path,
            on_progress,
        ) {
            Ok(hash) => hash,
            Err(err) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(err);
            }
        };

        if computed_sha256 != expected_sha256 {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "SHA-256 verification failed for {asset_name} (expected {expected_sha256}, got {computed_sha256}). Refused to stage installer."
            ));
        }

        let _ = fs::remove_file(&final_path);
        fs::rename(&tmp_path, &final_path).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            format!(
                "failed to finalize verified installer {}: {e}",
                final_path.display()
            )
        })?;
        strip_zone_identifier(&final_path);
        cleanup_old_msi_files(&updates_dir, asset_name);

        let msi_log = updates_dir.join("msi-upgrade.log");
        Ok(StagedUpdate {
            installed_from_version: current_version.to_owned(),
            target_version: target_version.to_owned(),
            asset_name: asset_name.to_owned(),
            source_location: msi_url.to_owned(),
            msi_path: final_path,
            msi_log_path: msi_log,
            sha256: computed_sha256,
            build_stamp_text: None,
        })
    }

    pub fn stage_local_share_msi(
        current_version: &str,
        target_version: &str,
        asset_name: &str,
        src_path: &Path,
        expected_sha256: Option<&str>,
        build_stamp_text: Option<String>,
        on_progress: impl FnMut(UpdateDownloadProgress),
    ) -> Result<StagedUpdate, String> {
        let updates_dir = updates_cache_dir();
        fs::create_dir_all(&updates_dir)
            .map_err(|e| format!("failed to create {}: {e}", updates_dir.display()))?;

        let tmp_path = updates_dir.join(format!("{asset_name}.download"));
        let final_path = updates_dir.join(asset_name);
        let _ = fs::remove_file(&tmp_path);

        let computed_sha256 = match copy_file_with_sha256(src_path, &tmp_path, on_progress) {
            Ok(hash) => hash,
            Err(err) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(err);
            }
        };

        if let Some(expected) = expected_sha256
            && computed_sha256 != expected
        {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "SHA-256 verification failed for {asset_name} (expected {expected}, got {computed_sha256}). Refused to stage installer."
            ));
        }

        let _ = fs::remove_file(&final_path);
        fs::rename(&tmp_path, &final_path).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            format!(
                "failed to finalize verified installer {}: {e}",
                final_path.display()
            )
        })?;
        strip_zone_identifier(&final_path);
        cleanup_old_msi_files(&updates_dir, asset_name);

        let msi_log = updates_dir.join("msi-upgrade.log");
        Ok(StagedUpdate {
            installed_from_version: current_version.to_owned(),
            target_version: target_version.to_owned(),
            asset_name: asset_name.to_owned(),
            source_location: src_path.display().to_string(),
            msi_path: final_path,
            msi_log_path: msi_log,
            sha256: computed_sha256,
            build_stamp_text,
        })
    }

    pub fn launch_staged_msi(
        staged: &StagedUpdate,
        relaunch_gui: bool,
    ) -> Result<InstallUpdateResult, String> {
        if !staged.msi_path.is_file() {
            return Err(format!(
                "Staged installer missing at {} — please download again.",
                staged.msi_path.display()
            ));
        }
        let stamp_target = staged
            .build_stamp_text
            .as_deref()
            .map(|content| (local_build_stamp_path(), content));
        launch_msi_waiter(
            &staged.msi_path,
            &staged.msi_log_path,
            relaunch_gui,
            stamp_target,
        )?;

        let short_sha = &staged.sha256[..12.min(staged.sha256.len())];
        let message = if relaunch_gui {
            format!(
                "SHA-256 verified ({short_sha}). Launching Windows Installer for v{} — RDPTab will close and reopen once the upgrade finishes.",
                staged.target_version
            )
        } else {
            format!(
                "SHA-256 verified ({short_sha}). Launched Windows Installer for v{} — exiting so files in Program Files can upgrade cleanly.",
                staged.target_version
            )
        };

        Ok(InstallUpdateResult {
            installed_from_version: staged.installed_from_version.clone(),
            target_version: staged.target_version.clone(),
            msi_asset_name: staged.asset_name.clone(),
            msi_download_url: staged.source_location.clone(),
            msi_path: Some(staged.msi_path.display().to_string()),
            msi_log_path: Some(staged.msi_log_path.display().to_string()),
            sha256: staged.sha256.clone(),
            dry_run: false,
            launched: true,
            message,
        })
    }

    pub fn download_verify_and_launch_msi(
        current_version: &str,
        target_version: &str,
        asset_name: &str,
        msi_url: &str,
        parsed_msi: &ParsedHttpUrl,
        expected_sha256: &str,
        relaunch_gui: bool,
    ) -> Result<InstallUpdateResult, String> {
        let staged = stage_remote_msi(
            current_version,
            target_version,
            asset_name,
            msi_url,
            parsed_msi,
            expected_sha256,
            |_| {},
        )?;
        launch_staged_msi(&staged, relaunch_gui)
    }

    fn cleanup_old_msi_files(dir: &Path, keep_name: &str) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            let removable_ext = path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("msi") || ext.eq_ignore_ascii_case("download")
            });
            if !name_str.eq_ignore_ascii_case(keep_name) && removable_ext {
                let _ = fs::remove_file(path);
            }
        }
    }

    fn ps_single_quote(s: &str) -> String {
        format!("'{}'", s.replace('\'', "''"))
    }

    fn encode_utf16le_base64(script: &str) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let b0 = chunk[0];
            let b1 = chunk.get(1).copied().unwrap_or(0);
            let b2 = chunk.get(2).copied().unwrap_or(0);
            out.push(TABLE[(b0 >> 2) as usize] as char);
            out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
            out.push(if chunk.len() > 1 {
                TABLE[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                TABLE[(b2 & 0x3F) as usize] as char
            } else {
                '='
            });
        }
        out
    }

    fn launch_msi_waiter(
        msi_path: &Path,
        msi_log: &Path,
        relaunch_gui: bool,
        stamp_write: Option<(PathBuf, &str)>,
    ) -> Result<(), String> {
        let msiexec = system32_exe("msiexec.exe");
        let ps_exe = system32_exe(r"WindowsPowerShell\v1.0\powershell.exe");

        if ps_exe.is_file() {
            let wait_pid = std::process::id();
            let clean = |p: &Path| p.display().to_string().replace('"', "");
            let msiexec_q = ps_single_quote(&clean(&msiexec));
            let msi_q = ps_single_quote(&clean(msi_path));
            let log_q = ps_single_quote(&clean(msi_log));
            let relaunch_lit = if relaunch_gui { "$true" } else { "$false" };
            let stamp_snippet = if let Some((stamp_path, stamp_content)) = stamp_write {
                let stamp_path_q = ps_single_quote(&clean(&stamp_path));
                let stamp_body_q = ps_single_quote(stamp_content);
                format!(
                    "try {{ \
                       $sp = {stamp_path_q}; \
                       $sd = Split-Path -Parent $sp; \
                       if ($sd) {{ New-Item -ItemType Directory -Force -Path $sd | Out-Null }}; \
                       [IO.File]::WriteAllText($sp, {stamp_body_q}, (New-Object System.Text.UTF8Encoding($false))) \
                     }} catch {{}}; "
                )
            } else {
                String::new()
            };
            let script = format!(
                "$ErrorActionPreference = 'SilentlyContinue'; \
                 try {{ Wait-Process -Id {wait_pid} -Timeout 15 -ErrorAction SilentlyContinue }} catch {{}}; \
                 Start-Sleep -Milliseconds 350; \
                 $msiexec = {msiexec_q}; \
                 $msiPath = {msi_q}; \
                 $logPath = {log_q}; \
                 $relaunch = {relaunch_lit}; \
                 $exitCode = 1223; \
                 try {{ \
                   $p = Start-Process -FilePath $msiexec -ArgumentList \"/i `\"$msiPath`\" /qb /norestart /L*v `\"$logPath`\"\" -Wait -PassThru; \
                   if ($p) {{ $exitCode = $p.ExitCode }} \
                 }} catch {{ $exitCode = 1223 }}; \
                 if ($exitCode -eq 0 -or $exitCode -eq 3010) {{ \
                   {stamp_snippet}\
                   if ($relaunch) {{ \
                     $pfExe = Join-Path $env:ProgramFiles 'RDPTab\\rdptab.exe'; \
                     if (Test-Path -LiteralPath $pfExe) {{ \
                       Start-Process -FilePath $pfExe -WorkingDirectory (Split-Path -Parent $pfExe) | Out-Null \
                     }} \
                   }} \
                 }}"
            );
            let encoded = encode_utf16le_base64(&script);
            Command::new(&ps_exe)
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-EncodedCommand",
                    &encoded,
                ])
                .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("failed to launch update helper {}: {e}", ps_exe.display()))?;
            return Ok(());
        }

        Command::new(&msiexec)
            .arg("/i")
            .arg(msi_path)
            .args(["/qb", "/norestart", "/L*v"])
            .arg(msi_log)
            .creation_flags(DETACHED_PROCESS)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("failed to launch {}: {e}", msiexec.display()))
    }

    pub fn shell_open_url(url: &str) -> Result<(), String> {
        let verb = to_wide_null("open");
        let target = to_wide_null(url);
        // SAFETY: Both pointers are NUL-terminated UTF-16 strings; `url` was validated as `https://`.
        let rc = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (rc.0 as isize) <= 32 {
            return Err(format!(
                "ShellExecuteW failed to open release URL (code {})",
                rc.0 as isize
            ));
        }
        Ok(())
    }
}
