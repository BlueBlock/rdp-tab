//! X.509 certificate inspection and interactive TLS Trust-On-First-Use (TOFU)
//! verification callback backed by `rdptab_core::TrustStore`.

use std::collections::HashSet;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc as std_mpsc};
use std::time::Duration;

use ironrdp_tls::CertificateValidationCallback;
use rdptab_core::{CertCheck, TabId, TrustStore, format_fingerprint_colons};
use sha2::{Digest as _, Sha256};
use tokio::sync::mpsc;
use tracing::warn;
use x509_cert::der::Decode as _;

use crate::frame::SessionEvent;

/// Human-readable summary of a server's leaf X.509 certificate for TLS trust dialogs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertificateSummary {
    /// X.509 Subject distinguished name (or fallback label if unparseable).
    pub subject: String,
    /// X.509 Issuer distinguished name (or fallback label if unparseable).
    pub issuer: String,
    /// Validity start timestamp (`NotBefore`).
    pub not_before: String,
    /// Validity end timestamp (`NotAfter`).
    pub not_after: String,
    /// Normalized 64-character lowercase SHA-256 hex digest of the raw DER bytes.
    pub sha256_hex: String,
    /// Uppercase colon-separated SHA-256 digest (`AA:BB:CC:...`) for visual verification.
    pub sha256_display: String,
    /// Non-fatal DER parsing note when X.509 metadata could not be decoded.
    pub parse_warning: Option<String>,
}

/// Inspects raw DER-encoded leaf certificate bytes, always computing the SHA-256 fingerprint
/// even if X.509 metadata fails to parse.
pub fn inspect_certificate_der(der: &[u8]) -> CertificateSummary {
    let digest = Sha256::digest(der);
    let mut sha256_hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut sha256_hex, "{byte:02x}");
    }
    let sha256_display = format_fingerprint_colons(&sha256_hex);

    match x509_cert::Certificate::from_der(der) {
        Ok(cert) => {
            let tbs = cert.tbs_certificate();
            let validity = tbs.validity();
            CertificateSummary {
                subject: tbs.subject().to_string(),
                issuer: tbs.issuer().to_string(),
                not_before: validity.not_before.to_string(),
                not_after: validity.not_after.to_string(),
                sha256_hex,
                sha256_display,
                parse_warning: None,
            }
        }
        Err(err) => CertificateSummary {
            subject: "<unparseable X.509 subject>".to_owned(),
            issuer: "<unparseable X.509 issuer>".to_owned(),
            not_before: "unknown".to_owned(),
            not_after: "unknown".to_owned(),
            sha256_hex,
            sha256_display,
            parse_warning: Some(err.to_string()),
        },
    }
}

/// Explicit user decision on an untrusted or changed server TLS certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsTrustDecision {
    /// Accept this certificate and persist its SHA-256 pin in `known_certs.toml`.
    TrustAndPin,
    /// Accept this certificate for the current tab session only (not saved to disk).
    TrustOnce,
    /// Reject the certificate and abort the TLS handshake before sending credentials.
    Reject,
}

/// Interactive TLS certificate trust prompt payload sent to the GUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsCertPrompt {
    /// Canonical `host:port` endpoint being verified.
    pub endpoint: String,
    /// Parsed certificate details and SHA-256 fingerprint.
    pub summary: CertificateSummary,
    /// Previously pinned SHA-256 fingerprint (formatted with colons) when a pin mismatch occurred.
    pub previous_fingerprint: Option<String>,
    /// Underlying platform/WebPKI validation failure reported by `rustls`.
    pub validation_error: String,
}

impl TlsCertPrompt {
    /// Returns `true` when this endpoint already had a different certificate pinned (high-risk warning!).
    pub fn is_mismatch(&self) -> bool {
        self.previous_fingerprint.is_some()
    }
}

/// One-shot responder that delivers the user's [`TlsTrustDecision`] back to the TLS verifier.
///
/// Dropping this responder without calling [`Self::respond`] automatically rejects the certificate
/// so closing a tab or exiting the application never leaves a handshake thread blocked.
pub struct TlsPromptResponder {
    sender: Option<std_mpsc::SyncSender<TlsTrustDecision>>,
}

impl TlsPromptResponder {
    /// Creates a new responder paired with a bounded single-slot channel.
    pub(crate) fn pair() -> (Self, std_mpsc::Receiver<TlsTrustDecision>) {
        let (tx, rx) = std_mpsc::sync_channel(1);
        (Self { sender: Some(tx) }, rx)
    }

    /// Sends the user's decision back to the awaiting TLS verifier.
    pub fn respond(mut self, decision: TlsTrustDecision) {
        if let Some(tx) = self.sender.take() {
            let _ = tx.send(decision);
        }
    }
}

impl Drop for TlsPromptResponder {
    fn drop(&mut self) {
        if let Some(tx) = self.sender.take() {
            let _ = tx.send(TlsTrustDecision::Reject);
        }
    }
}

impl fmt::Debug for TlsPromptResponder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsPromptResponder")
            .field("pending", &self.sender.is_some())
            .finish()
    }
}

/// Context used by [`build_tofu_cert_callback`] to evaluate pins and prompt the UI.
#[derive(Clone)]
pub struct TofuContext {
    /// Owning tab identifier.
    pub tab_id: TabId,
    /// Shared persistent TOFU pin store (`known_certs.toml`).
    pub trust_store: Arc<Mutex<TrustStore>>,
    /// Optional disk path for atomic persistence when the user selects [`TlsTrustDecision::TrustAndPin`].
    pub trust_store_path: Option<PathBuf>,
    /// Fingerprints accepted via [`TlsTrustDecision::TrustOnce`] for this tab's lifetime.
    pub session_trusted: Arc<Mutex<HashSet<String>>>,
    /// Event channel back to the UI thread.
    pub event_tx: mpsc::Sender<SessionEvent>,
    /// Cancellation flag set when the user closes or aborts the tab.
    pub cancelled: Arc<AtomicBool>,
    /// Optional GUI wake callback so the event loop pops the trust modal immediately.
    pub wake_ui: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl fmt::Debug for TofuContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TofuContext")
            .field("tab_id", &self.tab_id)
            .field("trust_store_path", &self.trust_store_path)
            .finish_non_exhaustive()
    }
}

/// Builds an `ironrdp_tls::CertificateValidationCallback` implementing strict-first TLS
/// verification with persistent TOFU pinning and interactive UI approval.
///
/// Invoked by `rustls` only when platform root / hostname validation fails.
pub fn build_tofu_cert_callback(ctx: TofuContext) -> CertificateValidationCallback {
    Arc::new(
        move |cert_der: &[u8], endpoint: &str, validation_error: &str| -> bool {
            if ctx.cancelled.load(Ordering::Acquire) {
                return false;
            }

            let summary = inspect_certificate_der(cert_der);
            let canonical_endpoint = endpoint.trim().to_ascii_lowercase();

            // Fast path 1: already accepted for this tab session (`TrustOnce`).
            {
                let session_trusted = ctx
                    .session_trusted
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if session_trusted.contains(&summary.sha256_hex) {
                    return true;
                }
            }

            // Fast path 2: already pinned in `known_certs.toml` (`TrustAndPin`).
            let previous_fingerprint = {
                let store = ctx
                    .trust_store
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                match store.check(&canonical_endpoint, &summary.sha256_hex) {
                    Ok(CertCheck::Trusted) => return true,
                    Ok(CertCheck::Mismatch { expected, .. }) => {
                        Some(format_fingerprint_colons(&expected))
                    }
                    Ok(CertCheck::Unknown { .. }) | Err(_) => None,
                }
            };

            // Ask the UI interactively without starving the multi-threaded Tokio runtime.
            let (responder, decision_rx) = TlsPromptResponder::pair();
            let prompt = TlsCertPrompt {
                endpoint: canonical_endpoint.clone(),
                summary: summary.clone(),
                previous_fingerprint,
                validation_error: validation_error.to_owned(),
            };

            let event = SessionEvent::TlsCertPrompt {
                tab_id: ctx.tab_id,
                prompt: Box::new(prompt),
                responder,
            };

            let decision = run_blocking_safe(|| {
                if ctx.event_tx.blocking_send(event).is_err() {
                    return TlsTrustDecision::Reject;
                }
                if let Some(wake) = &ctx.wake_ui {
                    wake();
                }
                loop {
                    if ctx.cancelled.load(Ordering::Acquire) {
                        return TlsTrustDecision::Reject;
                    }
                    match decision_rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(decision) => return decision,
                        Err(std_mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                            return TlsTrustDecision::Reject;
                        }
                    }
                }
            });

            match decision {
                TlsTrustDecision::TrustAndPin => {
                    {
                        let mut store = ctx
                            .trust_store
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        let subject = if summary.parse_warning.is_none() {
                            Some(summary.subject.clone())
                        } else {
                            None
                        };
                        if let Err(err) =
                            store.pin(&canonical_endpoint, &summary.sha256_hex, subject)
                        {
                            warn!(%err, endpoint = %canonical_endpoint, "Failed to record TLS certificate pin in memory");
                        } else if let Some(path) = &ctx.trust_store_path
                            && let Err(err) = store.save_to_file_atomic(path)
                        {
                            warn!(%err, path = %path.display(), "Failed to persist known_certs.toml");
                        }
                    }
                    ctx.session_trusted
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(summary.sha256_hex);
                    true
                }
                TlsTrustDecision::TrustOnce => {
                    ctx.session_trusted
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(summary.sha256_hex);
                    true
                }
                TlsTrustDecision::Reject => false,
            }
        },
    )
}

/// Runs a blocking wait safely whether invoked on a multi-threaded Tokio worker or a plain thread.
fn run_blocking_safe<R>(f: impl FnOnce() -> R) -> R {
    let on_multi_thread = tokio::runtime::Handle::try_current()
        .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread);
    if on_multi_thread {
        tokio::task::block_in_place(f)
    } else {
        f()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_der_still_produces_valid_sha256_and_warning() {
        let summary = inspect_certificate_der(b"not-a-valid-x509-der");
        assert_eq!(summary.sha256_hex.len(), 64);
        assert_eq!(summary.sha256_display.len(), 95);
        assert!(summary.parse_warning.is_some());
    }

    #[test]
    fn tofu_callback_auto_trusts_pinned_and_flags_mismatch() {
        let cert_a = b"synthetic-cert-a";
        let cert_b = b"synthetic-cert-b";
        let fp_a = inspect_certificate_der(cert_a).sha256_hex;

        let mut store = TrustStore::default();
        store.pin("lab.example.invalid:3389", &fp_a, None).unwrap();
        let store = Arc::new(Mutex::new(store));

        let (tx, mut rx) = mpsc::channel(8);
        let cb = build_tofu_cert_callback(TofuContext {
            tab_id: TabId(1),
            trust_store: Arc::clone(&store),
            trust_store_path: None,
            session_trusted: Arc::new(Mutex::new(HashSet::new())),
            event_tx: tx,
            cancelled: Arc::new(AtomicBool::new(false)),
            wake_ui: None,
        });

        // Pinned cert is accepted immediately without prompting.
        assert!(cb(cert_a, "LAB.EXAMPLE.INVALID:3389", "self-signed"));
        assert!(rx.try_recv().is_err());

        // Different cert triggers a mismatch prompt; rejecting returns false.
        let handle =
            std::thread::spawn(move || cb(cert_b, "lab.example.invalid:3389", "self-signed"));
        let ev = rx.blocking_recv().expect("expected TLS prompt");
        match ev {
            SessionEvent::TlsCertPrompt {
                prompt, responder, ..
            } => {
                assert!(prompt.is_mismatch());
                assert!(prompt.previous_fingerprint.is_some());
                responder.respond(TlsTrustDecision::Reject);
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(!handle.join().unwrap());
    }

    #[test]
    fn tofu_callback_trust_once_and_trust_and_pin_and_cancel() {
        let cert_a = b"synthetic-cert-once";
        let cert_b = b"synthetic-cert-pin";
        let store = Arc::new(Mutex::new(TrustStore::default()));
        let cancelled = Arc::new(AtomicBool::new(false));
        let (tx, mut rx) = mpsc::channel(8);

        let cb = build_tofu_cert_callback(TofuContext {
            tab_id: TabId(2),
            trust_store: Arc::clone(&store),
            trust_store_path: None,
            session_trusted: Arc::new(Mutex::new(HashSet::new())),
            event_tx: tx,
            cancelled: Arc::clone(&cancelled),
            wake_ui: None,
        });

        // TrustOnce accepts and caches in-memory for this tab without pinning to TrustStore.
        let cb_once = Arc::clone(&cb);
        let h1 =
            std::thread::spawn(move || cb_once(cert_a, "once.example.invalid:3389", "unknown CA"));
        if let Some(SessionEvent::TlsCertPrompt { responder, .. }) = rx.blocking_recv() {
            responder.respond(TlsTrustDecision::TrustOnce);
        }
        assert!(h1.join().unwrap());
        assert!(store.lock().unwrap().pins.is_empty());
        // Second call in same session succeeds immediately without prompting.
        assert!(cb(cert_a, "once.example.invalid:3389", "unknown CA"));
        assert!(rx.try_recv().is_err());

        // TrustAndPin records pin in TrustStore.
        let cb_pin = Arc::clone(&cb);
        let h2 =
            std::thread::spawn(move || cb_pin(cert_b, "pin.example.invalid:3389", "unknown CA"));
        if let Some(SessionEvent::TlsCertPrompt { responder, .. }) = rx.blocking_recv() {
            responder.respond(TlsTrustDecision::TrustAndPin);
        }
        assert!(h2.join().unwrap());
        let fp_b = inspect_certificate_der(cert_b).sha256_hex;
        assert_eq!(
            store
                .lock()
                .unwrap()
                .check("pin.example.invalid:3389", &fp_b)
                .unwrap(),
            CertCheck::Trusted
        );

        // Dropping responder while awaiting unblocks promptly with false.
        let cb_drop = Arc::clone(&cb);
        let h3 = std::thread::spawn(move || cb_drop(b"cert-c", "drop.example.invalid:3389", "err"));
        let ev = rx.blocking_recv().expect("expected prompt");
        drop(ev);
        assert!(!h3.join().unwrap());

        // Pre-cancelled flag rejects immediately.
        cancelled.store(true, Ordering::Release);
        assert!(!cb(b"cert-d", "cancel.example.invalid:3389", "err"));
    }

    #[test]
    fn tofu_callback_does_not_panic_inside_handle_block_on_thread() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let store = Arc::new(Mutex::new(TrustStore::default()));
        let (tx, mut rx) = mpsc::channel(4);

        let cb = build_tofu_cert_callback(TofuContext {
            tab_id: TabId(9),
            trust_store: store,
            trust_store_path: None,
            session_trusted: Arc::new(Mutex::new(HashSet::new())),
            event_tx: tx,
            cancelled: Arc::new(AtomicBool::new(false)),
            wake_ui: None,
        });

        let handle = rt.handle().clone();
        let worker = std::thread::spawn(move || {
            handle.block_on(async move {
                cb(
                    b"block-on-cert",
                    "blockon.example.invalid:3389",
                    "self-signed",
                )
            })
        });

        match rx.blocking_recv() {
            Some(SessionEvent::TlsCertPrompt { responder, .. }) => {
                responder.respond(TlsTrustDecision::TrustOnce);
            }
            other => panic!("expected TlsCertPrompt, got {other:?}"),
        }
        assert!(worker.join().unwrap());
    }
}
