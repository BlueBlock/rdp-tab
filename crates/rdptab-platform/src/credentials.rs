//! Native OS credential store integration (Windows Credential Manager on Windows,
//! with Keychain / Secret Service adapter seams on macOS and Linux).
//!
//! `RDPTab` never persists plaintext passwords or custom encrypted password files.

use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// Prefix applied to all OS credential targets owned by `RDPTab`.
pub const CREDENTIAL_TARGET_PREFIX: &str = "RDPTab/";

/// Errors from native OS credential lookups or updates.
#[derive(Debug, Error)]
pub enum CredentialError {
    /// Credential entry does not exist in the OS store.
    #[error("credential not found")]
    NotFound,
    /// Native OS credential API returned an error.
    #[error("OS credential store error: {0}")]
    OsError(String),
    /// Current platform adapter is not yet wired.
    #[error("OS credential store not yet implemented on this platform")]
    UnsupportedPlatform,
}

/// Zeroized in-memory username/password pair retrieved from the OS store or user prompt.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SecretCredential {
    /// Account username (for example, `DOMAIN\\user` or `user@domain`).
    pub username: String,
    /// Secret password, automatically zeroed on drop.
    pub password: Zeroizing<String>,
}

impl std::fmt::Debug for SecretCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretCredential")
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

/// Formats the canonical OS credential target name for a `host:port` endpoint
/// or a named credential key (for example, `cred/<id>`).
pub fn credential_target_name(endpoint: &str) -> String {
    format!(
        "{CREDENTIAL_TARGET_PREFIX}{}",
        endpoint.trim().to_ascii_lowercase()
    )
}

/// Returns the collision-proof OS credential store lookup key for a named
/// reusable credential (`cred/<id>` -> `RDPTab/cred/<id>` in Windows Credential Manager).
pub fn named_credential_key(credential_id: &str) -> String {
    format!("cred/{}", credential_id.trim().to_ascii_lowercase())
}

/// Cross-platform OS credential store boundary.
pub trait CredentialStore: Send + Sync + std::fmt::Debug {
    /// Human-readable name of the backing OS store.
    fn backend_name(&self) -> &'static str;

    /// Reads stored credentials for `endpoint`, if present.
    fn get(&self, endpoint: &str) -> Result<SecretCredential, CredentialError>;

    /// Stores or updates credentials for `endpoint` in the OS store.
    fn set(&self, endpoint: &str, cred: &SecretCredential) -> Result<(), CredentialError>;

    /// Deletes stored credentials for `endpoint`.
    fn delete(&self, endpoint: &str) -> Result<(), CredentialError>;
}

/// Returns the native OS credential store for the current platform.
pub fn native_credential_store() -> Box<dyn CredentialStore> {
    #[cfg(windows)]
    {
        Box::new(windows_impl::WindowsCredentialManager)
    }
    #[cfg(not(windows))]
    {
        Box::new(fallback_impl::StubCredentialStore)
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
        CredReadW, CredWriteW,
    };
    use windows::core::{PCWSTR, PWSTR};
    use zeroize::Zeroizing;

    use super::{CredentialError, CredentialStore, SecretCredential, credential_target_name};

    #[derive(Debug, Default)]
    pub struct WindowsCredentialManager;

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    impl CredentialStore for WindowsCredentialManager {
        fn backend_name(&self) -> &'static str {
            "Windows Credential Manager"
        }

        fn get(&self, endpoint: &str) -> Result<SecretCredential, CredentialError> {
            let target = to_wide_null(&credential_target_name(endpoint));
            let mut cred_ptr: *mut CREDENTIALW = ptr::null_mut();

            // SAFETY: `target` is NUL-terminated UTF-16 and `cred_ptr` is freed via `CredFree`.
            let res = unsafe {
                CredReadW(
                    PCWSTR(target.as_ptr()),
                    CRED_TYPE_GENERIC,
                    None,
                    &raw mut cred_ptr,
                )
            };
            if let Err(err) = res {
                if err.code() == ERROR_NOT_FOUND.to_hresult() {
                    return Err(CredentialError::NotFound);
                }
                return Err(CredentialError::OsError(err.to_string()));
            }

            let result = (|| {
                // SAFETY: `CredReadW` succeeded so `cred_ptr` points to a valid `CREDENTIALW`.
                let cred = unsafe { &*cred_ptr };
                let username = if cred.UserName.is_null() {
                    String::new()
                } else {
                    // SAFETY: Windows guarantees `UserName` is a NUL-terminated UTF-16 string.
                    unsafe { cred.UserName.to_string() }
                        .map_err(|e| CredentialError::OsError(e.to_string()))?
                };
                let password_str = if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0
                {
                    String::new()
                } else {
                    // SAFETY: Blob pointer is valid for `CredentialBlobSize` bytes.
                    let bytes = unsafe {
                        std::slice::from_raw_parts(
                            cred.CredentialBlob,
                            cred.CredentialBlobSize as usize,
                        )
                    };
                    if bytes.len() % 2 == 0 {
                        let units: Vec<u16> = bytes
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|c| u16::from_le_bytes(*c))
                            .collect();
                        String::from_utf16(&units)
                            .unwrap_or_else(|_| String::from_utf8_lossy(bytes).into_owned())
                    } else {
                        String::from_utf8_lossy(bytes).into_owned()
                    }
                };
                Ok(SecretCredential {
                    username,
                    password: Zeroizing::new(password_str),
                })
            })();

            // SAFETY: Always free the buffer returned by `CredReadW`.
            unsafe { CredFree(cred_ptr.cast()) };
            result
        }

        fn set(&self, endpoint: &str, cred: &SecretCredential) -> Result<(), CredentialError> {
            let mut target = to_wide_null(&credential_target_name(endpoint));
            let mut user = to_wide_null(&cred.username);
            let mut password_utf16: Vec<u8> = cred
                .password
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect();

            let blob_len = u32::try_from(password_utf16.len())
                .map_err(|_| CredentialError::OsError("password exceeds Win32 limit".to_owned()))?;

            let win_cred = CREDENTIALW {
                Type: CRED_TYPE_GENERIC,
                TargetName: PWSTR(target.as_mut_ptr()),
                UserName: PWSTR(user.as_mut_ptr()),
                CredentialBlobSize: blob_len,
                CredentialBlob: password_utf16.as_mut_ptr(),
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                ..Default::default()
            };

            // SAFETY: Pointers inside `win_cred` remain valid for the duration of `CredWriteW`.
            let res = unsafe { CredWriteW(&raw const win_cred, 0) };
            // Zeroize temporary UTF-16 byte buffer before returning.
            password_utf16.fill(0);
            res.map_err(|e| CredentialError::OsError(e.to_string()))
        }

        fn delete(&self, endpoint: &str) -> Result<(), CredentialError> {
            let target = to_wide_null(&credential_target_name(endpoint));
            // SAFETY: `target` is NUL-terminated UTF-16.
            let res = unsafe { CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None) };
            if let Err(err) = res {
                if err.code() == ERROR_NOT_FOUND.to_hresult() {
                    return Err(CredentialError::NotFound);
                }
                return Err(CredentialError::OsError(err.to_string()));
            }
            Ok(())
        }
    }
}

#[cfg(not(windows))]
mod fallback_impl {
    use super::{CredentialError, CredentialStore, SecretCredential};

    #[derive(Debug, Default)]
    pub struct StubCredentialStore;

    impl CredentialStore for StubCredentialStore {
        fn backend_name(&self) -> &'static str {
            #[cfg(target_os = "macos")]
            {
                "macOS Keychain (pending Slice 2 wiring)"
            }
            #[cfg(not(target_os = "macos"))]
            {
                "Secret Service / Keyring (pending Slice 2 wiring)"
            }
        }

        fn get(&self, _endpoint: &str) -> Result<SecretCredential, CredentialError> {
            Err(CredentialError::UnsupportedPlatform)
        }

        fn set(&self, _endpoint: &str, _cred: &SecretCredential) -> Result<(), CredentialError> {
            Err(CredentialError::UnsupportedPlatform)
        }

        fn delete(&self, _endpoint: &str) -> Result<(), CredentialError> {
            Err(CredentialError::UnsupportedPlatform)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_credential_debug_redacts_password() {
        let cred = SecretCredential {
            username: "ops".to_owned(),
            password: Zeroizing::new("super-secret-value".to_owned()),
        };
        let dbg = format!("{cred:?}");
        assert!(dbg.contains("[REDACTED]"));
        assert!(!dbg.contains("super-secret-value"));
    }

    #[test]
    fn target_name_is_normalized() {
        assert_eq!(
            credential_target_name("WIN-01.Example.Invalid:3389"),
            "RDPTab/win-01.example.invalid:3389"
        );
    }
}
