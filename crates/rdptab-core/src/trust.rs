//! TLS Trust-On-First-Use (TOFU) certificate fingerprint store (`known_certs.toml`).
//!
//! Stores only `host:port -> SHA-256 fingerprint` mappings—never private keys
//! or user credentials.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Error returned while loading or saving [`TrustStore`].
#[derive(Debug, Error)]
pub enum TrustStoreError {
    /// Failed to parse `known_certs.toml`.
    #[error("failed to parse known_certs.toml: {0}")]
    TomlDecode(#[from] toml::de::Error),
    /// Failed to serialize `known_certs.toml`.
    #[error("failed to serialize known_certs.toml: {0}")]
    TomlEncode(#[from] toml::ser::Error),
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

    /// Evaluates a presented server certificate fingerprint against stored pins.
    pub fn check(&self, endpoint: &str, presented_sha256: &str) -> Result<CertCheck, TrustStoreError> {
        let key = endpoint.trim().to_ascii_lowercase();
        let actual = normalize_fingerprint(presented_sha256)
            .ok_or(TrustStoreError::InvalidFingerprint)?;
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
        let normalized = normalize_fingerprint(sha256).ok_or(TrustStoreError::InvalidFingerprint)?;
        self.pins.insert(
            endpoint.trim().to_ascii_lowercase(),
            CertPin {
                sha256: normalized,
                subject,
            },
        );
        Ok(())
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
            .pin("win-01.example.invalid:3389", fp1, Some("CN=win-01".to_owned()))
            .unwrap();
        assert_eq!(
            store.check("WIN-01.EXAMPLE.INVALID:3389", fp1).unwrap(),
            CertCheck::Trusted
        );

        let check = store.check("win-01.example.invalid:3389", &fp2).unwrap();
        assert!(matches!(check, CertCheck::Mismatch { .. }));

        let roundtrip = TrustStore::from_toml_str(&store.to_toml_string().unwrap()).unwrap();
        assert_eq!(store, roundtrip);
    }
}
