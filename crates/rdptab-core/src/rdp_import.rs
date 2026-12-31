//! Read-only `.rdp` file importer supporting UTF-16 LE BOM, UTF-16 BE BOM,
//! UTF-8 BOM, and plain UTF-8 files.
//!
//! `RDPTab` never mutates imported `.rdp` files (preserving `rdpsign.exe`
//! signatures and staying cleanly separated from `RdpCraft`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::hosts::{
    AuthMode, HostEntry, ScaleMode, TransportKind, normalize_folder_path, split_host_port,
};

/// Error returned while reading or decoding a `.rdp` file.
#[derive(Debug, Error)]
pub enum RdpImportError {
    /// Filesystem I/O failure.
    #[error("failed to read .rdp file: {0}")]
    Io(#[from] std::io::Error),
    /// Invalid UTF-8 or UTF-16 byte sequence.
    #[error("invalid text encoding in .rdp file: {0}")]
    Encoding(String),
    /// File does not specify `full address:s:` (or `alternate full address:s:`).
    #[error(".rdp file is missing a target host (`full address:s:`)")]
    MissingAddress,
}

/// Parsed read-only view of an `.rdp` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedRdp {
    /// Source file path (if loaded from disk).
    pub source_path: Option<PathBuf>,
    /// Normalized host entry ready to launch in a tab.
    pub host: HostEntry,
    /// Optional fixed width from `desktopwidth:i:`.
    pub desktop_width: Option<u16>,
    /// Optional fixed height from `desktopheight:i:`.
    pub desktop_height: Option<u16>,
    /// Whether the `.rdp` file contains a `signature:s:` block.
    pub is_signed: bool,
    /// Count of extra Microsoft `.rdp` keys preserved in the file.
    pub total_key_count: usize,
}

/// Result of scanning a directory read-only for `.rdp` files.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RdpScanReport {
    /// Successfully imported `.rdp` entries sorted by display name.
    pub imported: Vec<ImportedRdp>,
    /// Files that could not be parsed alongside their error descriptions.
    pub errors: Vec<(PathBuf, String)>,
}

/// Parses raw bytes from a `.rdp` file into an [`ImportedRdp`].
pub fn parse_rdp_bytes(
    bytes: &[u8],
    source_path: Option<PathBuf>,
) -> Result<ImportedRdp, RdpImportError> {
    let text = decode_rdp_text(bytes)?;
    let keys = parse_rdp_keys(&text);

    let raw_addr = keys
        .get("full address")
        .or_else(|| keys.get("alternate full address"))
        .map(String::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or(RdpImportError::MissingAddress)?;

    let (address, port) = split_host_port(raw_addr, 3389).ok_or(RdpImportError::MissingAddress)?;
    let desktop_width = parse_positive_u16(&keys, "desktopwidth");
    let desktop_height = parse_positive_u16(&keys, "desktopheight");
    let scale_mode = parse_scale_mode(&keys);
    let transport = parse_transport(&keys);
    let is_signed = keys.get("signature").is_some_and(|v| !v.trim().is_empty());

    let display_name = source_path
        .as_deref()
        .and_then(Path::file_stem)
        .and_then(|s| s.to_str())
        .map_or_else(|| address.clone(), ToOwned::to_owned);

    let id = source_path.as_deref().map_or_else(
        || format!("rdp:{address}:{port}"),
        |p| format!("rdp:{}", p.display()),
    );

    let host = HostEntry {
        id,
        name: display_name,
        folder: "Imported .rdp".to_owned(),
        address,
        port,
        username: trimmed_opt(&keys, "username"),
        domain: trimmed_opt(&keys, "domain"),
        credential_id: None,
        gateway: trimmed_opt(&keys, "gatewayhostname"),
        auth: AuthMode::SspiSso,
        scale_mode,
        transport,
        clipboard: parse_i32(&keys, "redirectclipboard", 1) != 0,
        audio: parse_i32(&keys, "audiomode", 0) == 0,
        // Never auto-redirect local drives from an imported `.rdp` file; require explicit opt-in.
        shared_folders: Vec::new(),
        tags: vec!["rdp-file".to_owned()],
    };

    Ok(ImportedRdp {
        source_path,
        host,
        desktop_width,
        desktop_height,
        is_signed,
        total_key_count: keys.len(),
    })
}

fn parse_rdp_keys(text: &str) -> BTreeMap<String, String> {
    let mut keys = BTreeMap::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        // Standard format: `<key>:<type>:<value>` where type is `i`, `s`, or `b`.
        let mut parts = line.splitn(3, ':');
        let (Some(name), Some(_kind), Some(value)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let key = name.trim().to_ascii_lowercase();
        if !key.is_empty() {
            keys.insert(key, value.to_owned());
        }
    }
    keys
}

fn trimmed_opt(keys: &BTreeMap<String, String>, key: &str) -> Option<String> {
    keys.get(key)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn parse_positive_u16(keys: &BTreeMap<String, String>, key: &str) -> Option<u16> {
    keys.get(key)
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|&n| n > 0)
}

fn parse_i32(keys: &BTreeMap<String, String>, key: &str, default: i32) -> i32 {
    keys.get(key)
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(default)
}

fn parse_scale_mode(keys: &BTreeMap<String, String>) -> ScaleMode {
    if parse_i32(keys, "dynamic resolution", 1) != 0 {
        ScaleMode::FitResize
    } else if parse_i32(keys, "smart sizing", 0) != 0 {
        ScaleMode::SmartScale
    } else {
        ScaleMode::OneToOne
    }
}

fn parse_transport(keys: &BTreeMap<String, String>) -> TransportKind {
    match trimmed_opt(keys, "pcb") {
        Some(pcb) => {
            let enhanced_mode = pcb.to_ascii_lowercase().contains("enhancedmode=1");
            let vm_id = pcb.split(';').next().unwrap_or(&pcb).trim().to_owned();
            TransportKind::HyperVVmConnect {
                vm_id,
                enhanced_mode,
            }
        }
        None => TransportKind::Standard,
    }
}

/// Lightweight read-only change-detection snapshot of `.rdp` files in a watched folder tree.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RdpDirSnapshot {
    /// Sorted `(path, byte_len, modified_nanos_since_epoch)` entries for `.rdp` files.
    pub entries: Vec<(PathBuf, u64, Option<u128>)>,
    /// Non-fatal traversal errors encountered inside subdirectories.
    pub dir_errors: Vec<(PathBuf, String)>,
}

/// Scans a directory non-recursively for `.rdp` files and imports valid entries.
///
/// Unreadable or invalid `.rdp` files are recorded in [`RdpScanReport::errors`]
/// so callers can surface diagnostics without aborting the scan.
pub fn scan_rdp_directory(dir: &Path) -> Result<RdpScanReport, RdpImportError> {
    let mut report = RdpScanReport::default();

    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !is_rdp_file(&path) {
            continue;
        }
        match std::fs::read(&path)
            .map_err(RdpImportError::Io)
            .and_then(|b| parse_rdp_bytes(&b, Some(path.clone())))
        {
            Ok(rdp) => report.imported.push(rdp),
            Err(err) => report.errors.push((path, err.to_string())),
        }
    }

    report
        .imported
        .sort_by_key(|a| a.host.name.to_ascii_lowercase());
    Ok(report)
}

/// Computes a lightweight strictly read-only snapshot of `.rdp` files under `dir`
/// up to `max_depth` nested subdirectories (skipping directory symlinks to prevent cycles).
pub fn snapshot_rdp_directory(
    dir: &Path,
    max_depth: usize,
) -> Result<RdpDirSnapshot, RdpImportError> {
    // Verify the root directory itself is readable so callers see a clean error if missing.
    let _ = std::fs::read_dir(dir)?;
    let mut snapshot = RdpDirSnapshot::default();
    collect_snapshot_recursive(dir, 0, max_depth, &mut snapshot);
    snapshot.entries.sort_by(|a, b| a.0.cmp(&b.0));
    snapshot.dir_errors.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(snapshot)
}

fn collect_snapshot_recursive(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    snapshot: &mut RdpDirSnapshot,
) {
    let read_dir = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) => {
            snapshot
                .dir_errors
                .push((dir.to_path_buf(), err.to_string()));
            return;
        }
    };

    for entry in read_dir {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        let Ok(sym_meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if sym_meta.file_type().is_dir() && !sym_meta.file_type().is_symlink() {
            if depth < max_depth {
                collect_snapshot_recursive(&path, depth + 1, max_depth, snapshot);
            }
            continue;
        }
        if is_rdp_extension(&path)
            && let Ok(meta) = std::fs::metadata(&path)
            && meta.is_file()
        {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos());
            snapshot.entries.push((path, meta.len(), mtime));
        }
    }
}

/// Scans `dir` read-only for `.rdp` files up to `max_depth` nested subdirectories.
///
/// Never modifies or writes any file, preserving `rdpsign.exe` signatures.
/// Sets each imported entry's `host.folder` to the relative subfolder path within `dir`
/// (or empty string for files directly inside `dir`).
pub fn scan_rdp_directory_recursive(
    dir: &Path,
    max_depth: usize,
) -> Result<RdpScanReport, RdpImportError> {
    // Ensure missing/unreadable root surfaces as an error to the caller.
    let _ = std::fs::read_dir(dir)?;
    let mut report = RdpScanReport::default();
    scan_recursive_inner(dir, dir, 0, max_depth, &mut report);
    report.imported.sort_by(|a, b| {
        a.host
            .folder
            .to_ascii_lowercase()
            .cmp(&b.host.folder.to_ascii_lowercase())
            .then_with(|| {
                a.host
                    .name
                    .to_ascii_lowercase()
                    .cmp(&b.host.name.to_ascii_lowercase())
            })
            .then_with(|| a.source_path.cmp(&b.source_path))
    });
    Ok(report)
}

fn scan_recursive_inner(
    root: &Path,
    dir: &Path,
    depth: usize,
    max_depth: usize,
    report: &mut RdpScanReport,
) {
    let read_dir = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) => {
            report.errors.push((dir.to_path_buf(), err.to_string()));
            return;
        }
    };

    for entry in read_dir {
        let entry = match entry {
            Ok(e) => e,
            Err(err) => {
                report.errors.push((dir.to_path_buf(), err.to_string()));
                continue;
            }
        };
        let path = entry.path();
        let Ok(sym_meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if sym_meta.file_type().is_dir() && !sym_meta.file_type().is_symlink() {
            if depth < max_depth {
                scan_recursive_inner(root, &path, depth + 1, max_depth, report);
            }
            continue;
        }
        if !is_rdp_file(&path) {
            continue;
        }
        match std::fs::read(&path)
            .map_err(RdpImportError::Io)
            .and_then(|b| parse_rdp_bytes(&b, Some(path.clone())))
        {
            Ok(mut rdp) => {
                let rel_folder = path
                    .parent()
                    .and_then(|p| p.strip_prefix(root).ok())
                    .map(|p| normalize_folder_path(&p.to_string_lossy()))
                    .unwrap_or_default();
                rdp.host.folder = rel_folder;
                report.imported.push(rdp);
            }
            Err(err) => report.errors.push((path, err.to_string())),
        }
    }
}

fn is_rdp_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("rdp"))
}

fn is_rdp_file(path: &Path) -> bool {
    is_rdp_extension(path) && path.is_file()
}

fn decode_rdp_text(bytes: &[u8]) -> Result<String, RdpImportError> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        if rest.len() % 2 != 0 {
            return Err(RdpImportError::Encoding(
                "odd UTF-16 LE byte length".to_owned(),
            ));
        }
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return String::from_utf16(&units)
            .map_err(|e| RdpImportError::Encoding(format!("UTF-16 LE decode failed: {e}")));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        if rest.len() % 2 != 0 {
            return Err(RdpImportError::Encoding(
                "odd UTF-16 BE byte length".to_owned(),
            ));
        }
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        return String::from_utf16(&units)
            .map_err(|e| RdpImportError::Encoding(format!("UTF-16 BE decode failed: {e}")));
    }
    let utf8 = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8(utf8.to_vec())
        .map_err(|e| RdpImportError::Encoding(format!("UTF-8 decode failed: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_utf16_le_bom_rdp_file_without_auto_drive_redirection() {
        let content = "full address:s:win-srv-01.example.invalid:3391\r\n\
                       username:s:ops\r\n\
                       gatewayhostname:s:gw.example.invalid\r\n\
                       drivestoredirect:s:*\r\n\
                       redirectclipboard:i:1\r\n\
                       audiomode:i:2\r\n\
                       signature:s:AQABAAAA\r\n";
        let mut bytes = vec![0xFF, 0xFE];
        for unit in content.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }

        let parsed = parse_rdp_bytes(&bytes, Some(PathBuf::from("WinSrv01.rdp"))).unwrap();
        assert_eq!(parsed.host.name, "WinSrv01");
        assert_eq!(parsed.host.address, "win-srv-01.example.invalid");
        assert_eq!(parsed.host.port, 3391);
        assert_eq!(parsed.host.username.as_deref(), Some("ops"));
        assert_eq!(parsed.host.gateway.as_deref(), Some("gw.example.invalid"));
        assert!(parsed.host.clipboard);
        assert!(!parsed.host.audio);
        assert_eq!(parsed.host.shared_folders.len(), 0);
        assert!(parsed.is_signed);
    }

    #[test]
    fn detects_hyperv_vmconnect_pcb() {
        let content = b"full address:s:hv-host.example.invalid:2179\npcb:s:11111111-2222-3333-4444-555555555555;EnhancedMode=1\n";
        let parsed = parse_rdp_bytes(content, None).unwrap();
        assert_eq!(
            parsed.host.transport,
            TransportKind::HyperVVmConnect {
                vm_id: "11111111-2222-3333-4444-555555555555".to_owned(),
                enhanced_mode: true,
            }
        );
    }

    #[test]
    fn recursive_scan_and_snapshot_preserve_signed_rdp_files_read_only() {
        let root = std::env::temp_dir().join(format!("rdptab_rdp_watch_{}", std::process::id()));
        let nested = root.join("Prod").join("SQL");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&nested).unwrap();

        let signed_text = "full address:s:sql-01.example.invalid:3389\r\n\
                           username:s:dba\r\n\
                           signature:s:SIGNED_PAYLOAD_12345\r\n";
        let mut utf16_bytes = vec![0xFF, 0xFE];
        for unit in signed_text.encode_utf16() {
            utf16_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let signed_path = nested.join("SQL-01.rdp");
        std::fs::write(&signed_path, &utf16_bytes).unwrap();
        let root_path = root.join("Jump.rdp");
        std::fs::write(&root_path, b"full address:s:jump.example.invalid:3390\n").unwrap();

        let snap1 = snapshot_rdp_directory(&root, 4).unwrap();
        assert_eq!(snap1.entries.len(), 2);

        let report = scan_rdp_directory_recursive(&root, 4).unwrap();
        assert_eq!(report.errors.len(), 0);
        assert_eq!(report.imported.len(), 2);
        assert_eq!(report.imported[0].host.name, "Jump");
        assert_eq!(report.imported[0].host.folder, "");
        assert_eq!(report.imported[1].host.name, "SQL-01");
        assert_eq!(report.imported[1].host.folder, "Prod/SQL");
        assert!(report.imported[1].is_signed);

        // Verify byte-for-byte immutability of signed `.rdp` file.
        let bytes_after = std::fs::read(&signed_path).unwrap();
        assert_eq!(bytes_after, utf16_bytes);

        // Snapshot stays identical when unchanged, and changes when a new `.rdp` is added.
        let snap2 = snapshot_rdp_directory(&root, 4).unwrap();
        assert_eq!(snap1, snap2);
        std::fs::write(
            root.join("App02.rdp"),
            b"full address:s:app02.example.invalid\n",
        )
        .unwrap();
        let snap3 = snapshot_rdp_directory(&root, 4).unwrap();
        assert_ne!(snap1, snap3);
        assert_eq!(snap3.entries.len(), 3);

        let _ = std::fs::remove_dir_all(&root);
    }
}
