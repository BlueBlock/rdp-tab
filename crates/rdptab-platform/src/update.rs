//! Native OS opt-in update check and SHA-256 verified Windows MSI installer launcher.
//!
//! - Zero automatic background phone-home: these functions are called ONLY when the user
//!   explicitly runs `rdptab update` or clicks **Updates** in the GUI.
//! - Windows uses native `WinHTTP` (OS proxy + Windows Trusted Root CA store, blocking
//!   HTTPS->HTTP redirect downgrades) and `sha2::Sha256` streaming verification before
//!   launching `msiexec.exe /i <msi> /qb /norestart /L*v <log>`.
//! - macOS and Linux check GitHub Releases via system `curl` (`--proto =https --tlsv1.2`)
//!   and direct the user to the verified GitHub Release page for `.dmg` / `.tar.gz` downloads.

use rdptab_core::{
    InstallUpdateResult, ParsedHttpUrl, UpdateCheckResult, UpdateStatusKind, default_feed_url,
    parse_github_releases_payload, parse_sha256sums_for_asset, sanitize_msi_filename,
    should_include_prereleases, validate_github_download_url, validate_https_url,
};

const MAX_RESPONSE_BYTES: usize = 512 * 1024;
#[cfg(windows)]
const MAX_MSI_BYTES: u64 = 128 * 1024 * 1024;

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
    use std::io::Write as _;
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::process::CommandExt as _;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use sha2::{Digest as _, Sha256};
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_FLAG_SECURE,
        WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders,
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
        WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
    };
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::PCWSTR;

    use super::{InstallUpdateResult, MAX_MSI_BYTES, MAX_RESPONSE_BYTES, ParsedHttpUrl};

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

    fn winhttp_download_and_sha256(
        url: &ParsedHttpUrl,
        current_version: &str,
        dest_path: &Path,
    ) -> Result<String, String> {
        let (_session, _connect, request) =
            winhttp_open_request(url, current_version, false, (5_000, 10_000, 10_000, 60_000))?;

        let mut file = File::create(dest_path)
            .map_err(|e| format!("failed to create {}: {e}", dest_path.display()))?;
        let mut hasher = Sha256::new();
        let mut total_bytes = 0u64;
        let mut buf = vec![0u8; 64 * 1024];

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
        }

        file.flush()
            .map_err(|e| format!("failed flushing {}: {e}", dest_path.display()))?;
        if total_bytes == 0 {
            return Err("downloaded MSI was empty (0 bytes)".to_owned());
        }

        let digest = hasher.finalize();
        let mut hex = String::with_capacity(64);
        for byte in digest {
            let _ = write!(hex, "{byte:02x}");
        }
        Ok(hex)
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
        let updates_dir = updates_cache_dir();
        fs::create_dir_all(&updates_dir)
            .map_err(|e| format!("failed to create {}: {e}", updates_dir.display()))?;

        let tmp_path = updates_dir.join(format!("{asset_name}.download"));
        let final_path = updates_dir.join(asset_name);
        let _ = fs::remove_file(&tmp_path);

        let computed_sha256 =
            match winhttp_download_and_sha256(parsed_msi, current_version, &tmp_path) {
                Ok(hash) => hash,
                Err(err) => {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(err);
                }
            };

        if computed_sha256 != expected_sha256 {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "SHA-256 verification failed for {asset_name} (expected {expected_sha256}, got {computed_sha256}). Refused to launch installer."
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
        cleanup_old_msi_files(&updates_dir, asset_name);

        let msi_log = updates_dir.join("msi-upgrade.log");
        launch_msi_waiter(&final_path, &msi_log, relaunch_gui)?;

        let message = if relaunch_gui {
            format!(
                "SHA-256 verified ({}). Launching Windows Installer for v{target_version} — RDPTab will close and reopen once the upgrade finishes.",
                &computed_sha256[..12]
            )
        } else {
            format!(
                "SHA-256 verified ({}). Launched Windows Installer for v{target_version} — exiting so files in Program Files can upgrade cleanly.",
                &computed_sha256[..12]
            )
        };

        Ok(InstallUpdateResult {
            installed_from_version: current_version.to_owned(),
            target_version: target_version.to_owned(),
            msi_asset_name: asset_name.to_owned(),
            msi_download_url: msi_url.to_owned(),
            msi_path: Some(final_path.display().to_string()),
            msi_log_path: Some(msi_log.display().to_string()),
            sha256: computed_sha256,
            dry_run: false,
            launched: true,
            message,
        })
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
                 if ($relaunch -and ($exitCode -eq 0 -or $exitCode -eq 3010)) {{ \
                   $pfExe = Join-Path $env:ProgramFiles 'RDPTab\\rdptab.exe'; \
                   if (Test-Path -LiteralPath $pfExe) {{ \
                     Start-Process -FilePath $pfExe -WorkingDirectory (Split-Path -Parent $pfExe) | Out-Null \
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
