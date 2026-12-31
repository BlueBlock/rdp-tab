//! TLS Trust-On-First-Use (TOFU) certificate fingerprint store (`known_certs.toml`).
//!
//! Stores only `host:port -> SHA-256 fingerprint` mappings—never private keys
//! or user credentials.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use thiserror::Error;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Error returned while loading or saving [`TrustStore`].
#[derive(Debug, Error)]
pub enum TrustStoreError {
    /// Failed to parse `known_certs.toml`.
    #[error("failed to parse known_certs.toml: {0}")]
    TomlDecode(#[from] toml::de::Error),
    /// Failed to serialize `known_certs.toml`.
    #[error("failed to serialize known_certs.toml: {0}")]
    TomlEncode(#[from] toml::ser::Error),
    /// Filesystem I/O failure while reading or writing `known_certs.toml`.
    #[error("known_certs.toml I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Invalid SHA-256 hex fingerprint.
    #[error("invalid SHA-256 certificate fingerprint")]
    InvalidFingerprint,
}

/// Result of checking a server's presented certificate fingerprint against [`TrustStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CertCheck {
    /// Fingerprint matches the previously pinned certificate for this endpoint.
    Trusted,
    /// Endpoint has never been pinned; UI must ask the user before trusting.
    Unknown {
        /// Normalized lowercase SHA-256 hex fingerprint.
        fingerprint: String,
    },
    /// Endpoint was pinned to a different certificate—warn prominently!
    Mismatch {
        /// Previously pinned SHA-256 fingerprint.
        expected: String,
        /// Newly presented SHA-256 fingerprint.
        actual: String,
    },
}

/// Persistent TOFU pin record for one endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertPin {
    /// Lowercase 64-char SHA-256 hex fingerprint (no colons).
    pub sha256: String,
    /// Optional subject CN recorded for human recognition in dialogs.
    #[serde(default)]
    pub subject: Option<String>,
}

/// Collection of pinned TLS certificates keyed by canonical `host:port`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TrustStore {
    /// Map of lowercase `host:port` to pinned SHA-256 metadata.
    #[serde(default)]
    pub pins: BTreeMap<String, CertPin>,
}

impl TrustStore {
    /// Parses a [`TrustStore`] from TOML.
    pub fn from_toml_str(input: &str) -> Result<Self, TrustStoreError> {
        Ok(toml::from_str(input)?)
    }

    /// Serializes this [`TrustStore`] as pretty TOML.
    pub fn to_toml_string(&self) -> Result<String, TrustStoreError> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Loads a [`TrustStore`] from disk, returning an empty store when `path` does not exist.
    pub fn load_from_file(path: &Path) -> Result<Self, TrustStoreError> {
        match std::fs::read_to_string(path) {
            Ok(content) => Self::from_toml_str(&content),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(TrustStoreError::Io(err)),
        }
    }

    /// Persists this [`TrustStore`] atomically via a sibling temporary file and rename.
    pub fn save_to_file_atomic(&self, path: &Path) -> Result<(), TrustStoreError> {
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
            .unwrap_or("known_certs.toml");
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
            return Err(TrustStoreError::Io(err));
        }

        if let Err(err) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(TrustStoreError::Io(err));
        }
        Ok(())
    }

    /// Evaluates a presented server certificate fingerprint against stored pins.
    pub fn check(
        &self,
        endpoint: &str,
        presented_sha256: &str,
    ) -> Result<CertCheck, TrustStoreError> {
        let key = endpoint.trim().to_ascii_lowercase();
        let actual =
            normalize_fingerprint(presented_sha256).ok_or(TrustStoreError::InvalidFingerprint)?;
        match self.pins.get(&key) {
            None => Ok(CertCheck::Unknown {
                fingerprint: actual,
            }),
            Some(pin) => {
                let expected = normalize_fingerprint(&pin.sha256)
                    .unwrap_or_else(|| pin.sha256.to_ascii_lowercase());
                if expected == actual {
                    Ok(CertCheck::Trusted)
                } else {
                    Ok(CertCheck::Mismatch { expected, actual })
                }
            }
        }
    }

    /// Records or replaces the pinned SHA-256 fingerprint for `endpoint`.
    pub fn pin(
        &mut self,
        endpoint: &str,
        sha256: &str,
        subject: Option<String>,
    ) -> Result<(), TrustStoreError> {
        let normalized =
            normalize_fingerprint(sha256).ok_or(TrustStoreError::InvalidFingerprint)?;
        self.pins.insert(
            endpoint.trim().to_ascii_lowercase(),
            CertPin {
                sha256: normalized,
                subject,
            },
        );
        Ok(())
    }

    /// Removes the pinned certificate for `endpoint`, returning `true` if one existed.
    pub fn unpin(&mut self, endpoint: &str) -> bool {
        self.pins
            .remove(&endpoint.trim().to_ascii_lowercase())
            .is_some()
    }
}

/// Normalizes a SHA-256 hex fingerprint (stripping `:` / spaces) into 64 lowercase hex digits.
pub fn normalize_fingerprint(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !matches!(c, ':' | ' ' | '-'))
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if cleaned.len() == 64 && cleaned.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(cleaned)
    } else {
        None
    }
}

/// Formats a normalized 64-char hex SHA-256 fingerprint into uppercase colon-separated pairs
/// (`AA:BB:CC:...`) for clear human comparison in TLS trust dialogs.
pub fn format_fingerprint_colons(raw: &str) -> String {
    let Some(norm) = normalize_fingerprint(raw) else {
        return raw.to_owned();
    };
    let upper = norm.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    let mut out = String::with_capacity(64 + 31);
    for (idx, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        if idx > 0 {
            out.push(':');
        }
        out.push(char::from(pair[0]));
        out.push(char::from(pair[1]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tofu_lifecycle_detects_unknown_trusted_and_mismatch() {
        let fp1 = "AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99";
        let fp2 = "11".repeat(32);

        let mut store = TrustStore::default();
        assert!(matches!(
            store.check("win-01.example.invalid:3389", fp1).unwrap(),
            CertCheck::Unknown { .. }
        ));

        store
            .pin(
                "win-01.example.invalid:3389",
                fp1,
                Some("CN=win-01".to_owned()),
            )
            .unwrap();
        assert_eq!(
            store.check("WIN-01.EXAMPLE.INVALID:3389", fp1).unwrap(),
            CertCheck::Trusted
        );

        let check = store.check("win-01.example.invalid:3389", &fp2).unwrap();
        assert!(matches!(check, CertCheck::Mismatch { .. }));

        let roundtrip = TrustStore::from_toml_str(&store.to_toml_string().unwrap()).unwrap();
        assert_eq!(store, roundtrip);

        assert!(store.unpin("WIN-01.EXAMPLE.INVALID:3389"));
        assert!(!store.unpin("WIN-01.EXAMPLE.INVALID:3389"));
    }

    #[test]
    fn formats_fingerprint_with_uppercase_colons() {
        let raw = "0123456789abcdef".repeat(4);
        let formatted = format_fingerprint_colons(&raw);
        assert_eq!(formatted.len(), 95);
        assert!(formatted.starts_with("01:23:45:67:89:AB:CD:EF:"));
        assert_eq!(normalize_fingerprint(&formatted), Some(raw));
    }

    #[test]
    fn atomic_save_and_load_roundtrip_and_overwrite() {
        let dir = std::env::temp_dir().join(format!(
            "rdptab_trust_test_{}_{}",
            std::process::id(),
            TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let path = dir.join("known_certs.toml");

        // Missing file loads cleanly as empty store.
        let initial = TrustStore::load_from_file(&path).unwrap();
        assert!(initial.pins.is_empty());

        let mut store = TrustStore::default();
        let fp1 = "aa".repeat(32);
        store
            .pin(
                "srv-01.example.invalid:3389",
                &fp1,
                Some("CN=srv-01".to_owned()),
            )
            .unwrap();
        store.save_to_file_atomic(&path).unwrap();

        let reloaded = TrustStore::load_from_file(&path).unwrap();
        assert_eq!(reloaded, store);

        // Overwrite existing file atomically with updated pin.
        let fp2 = "bb".repeat(32);
        store
            .pin(
                "srv-01.example.invalid:3389",
                &fp2,
                Some("CN=srv-01-v2".to_owned()),
            )
            .unwrap();
        store.save_to_file_atomic(&path).unwrap();

        let reloaded2 = TrustStore::load_from_file(&path).unwrap();
        assert_eq!(reloaded2, store);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
