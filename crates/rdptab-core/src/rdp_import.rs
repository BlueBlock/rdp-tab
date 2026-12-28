//! Read-only `.rdp` file importer supporting UTF-16 LE BOM, UTF-16 BE BOM,
//! UTF-8 BOM, and plain UTF-8 files.
//!
//! `RDPTab` never mutates imported `.rdp` files (preserving `rdpsign.exe`
//! signatures and staying cleanly separated from `RdpCraft`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::hosts::{AuthMode, HostEntry, ScaleMode, TransportKind, split_host_port};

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

/// Scans a directory non-recursively for `.rdp` files and imports valid entries.
///
/// Unreadable or invalid `.rdp` files are recorded in [`RdpScanReport::errors`]
/// so callers can surface diagnostics without aborting the scan.
pub fn scan_rdp_directory(dir: &Path) -> Result<RdpScanReport, RdpImportError> {
    let mut report = RdpScanReport::default();

    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let is_rdp = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("rdp"));
        if !is_rdp || !path.is_file() {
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

fn decode_rdp_text(bytes: &[u8]) -> Result<String, RdpImportError> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        if rest.len() % 2 != 0 {
            return Err(RdpImportError::Encoding("odd UTF-16 LE byte length".to_owned()));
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
            return Err(RdpImportError::Encoding("odd UTF-16 BE byte length".to_owned()));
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
}
