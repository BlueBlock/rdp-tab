//! Frame update types, remote pointer payloads, and session command/event channels
//! shared between `rdptab-engine`, `rdptab-gpu`, and the `rdptab` UI.

use std::fmt;
use std::num::NonZeroU16;
use std::sync::Arc;

use ironrdp_client::rdp::{AutoReconnectDecision, DesktopUpdate};
use ironrdp_graphics::pointer::DecodedPointer;
use ironrdp_pdu::geometry::InclusiveRectangle;
use rdptab_core::TabId;
use tokio::sync::oneshot;

use crate::tls::{TlsCertPrompt, TlsPromptResponder};

/// Inclusive dirty-rectangle coordinates inside a remote desktop framebuffer
/// (matching `ironrdp_pdu::geometry::InclusiveRectangle`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirtyRect {
    /// Left X pixel coordinate (inclusive).
    pub left: u16,
    /// Top Y pixel coordinate (inclusive).
    pub top: u16,
    /// Right X pixel coordinate (inclusive).
    pub right: u16,
    /// Bottom Y pixel coordinate (inclusive).
    pub bottom: u16,
}

impl DirtyRect {
    /// Width of the dirty rectangle in pixels (`right - left + 1`), or `None` if inverted.
    pub fn width(self) -> Option<u16> {
        self.right.checked_sub(self.left)?.checked_add(1)
    }

    /// Height of the dirty rectangle in pixels (`bottom - top + 1`), or `None` if inverted.
    pub fn height(self) -> Option<u16> {
        self.bottom.checked_sub(self.top)?.checked_add(1)
    }

    /// Convenience helper for a full-frame inclusive rectangle.
    pub fn full(width: NonZeroU16, height: NonZeroU16) -> Self {
        Self {
            left: 0,
            top: 0,
            right: width.get() - 1,
            bottom: height.get() - 1,
        }
    }
}

impl From<InclusiveRectangle> for DirtyRect {
    fn from(rect: InclusiveRectangle) -> Self {
        Self {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        }
    }
}

/// A validated partial or full framebuffer update in `IronRDP`'s native `0x00RRGGBB` format.
///
/// On little-endian systems (`x86_64` / `aarch64`), each `u32` has in-memory bytes `[B, G, R, 0x00]`,
/// which uploads directly into `wgpu::TextureFormat::Bgra8Unorm` without CPU swizzling.
#[derive(Debug, Clone)]
pub struct DesktopFrameUpdate {
    /// Packed `0x00RRGGBB` pixels for `region` in row-major order.
    pub pixels: Vec<u32>,
    /// Full remote desktop width in pixels.
    pub full_width: NonZeroU16,
    /// Full remote desktop height in pixels.
    pub full_height: NonZeroU16,
    /// Changed inclusive region inside `(full_width, full_height)`.
    pub region: DirtyRect,
}

impl DesktopFrameUpdate {
    /// Validates geometry and pixel buffer length before accepting an update.
    pub fn new(
        pixels: Vec<u32>,
        full_width: NonZeroU16,
        full_height: NonZeroU16,
        region: DirtyRect,
    ) -> Option<Self> {
        let rw = region.width()?;
        let rh = region.height()?;
        if region.right >= full_width.get() || region.bottom >= full_height.get() {
            return None;
        }
        let expected = usize::from(rw).checked_mul(usize::from(rh))?;
        (pixels.len() == expected).then_some(Self {
            pixels,
            full_width,
            full_height,
            region,
        })
    }

    /// Converts an `IronRDP` [`DesktopUpdate`] directly with zero pixel copying or swizzling.
    pub fn from_ironrdp(update: DesktopUpdate) -> Option<Self> {
        let (pixels, full_width, full_height, rect) = update.into_parts();
        Self::new(pixels, full_width, full_height, DirtyRect::from(rect))
    }
}

/// Decoded RGBA remote cursor bitmap received from the RDP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointerBitmap {
    /// Cursor width in pixels.
    pub width: u16,
    /// Cursor height in pixels.
    pub height: u16,
    /// Hotspot X offset in pixels from the left edge.
    pub hotspot_x: u16,
    /// Hotspot Y offset in pixels from the top edge.
    pub hotspot_y: u16,
    /// Straight-alpha RGBA bytes (`width * height * 4`).
    pub rgba: Vec<u8>,
}

impl PointerBitmap {
    /// Wraps a decoded `IronRDP` pointer bitmap.
    pub fn from_decoded(ptr: &DecodedPointer) -> Self {
        Self {
            width: ptr.width,
            height: ptr.height,
            hotspot_x: ptr.hotspot_x,
            hotspot_y: ptr.hotspot_y,
            rgba: ptr.bitmap_data.clone(),
        }
    }
}

/// Desired remote cursor shape while hovering over a tab's remote desktop viewport.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RemotePointer {
    /// Standard OS default arrow cursor.
    #[default]
    Default,
    /// Hide the local cursor over the remote viewport.
    Hidden,
    /// Custom RGBA bitmap cursor supplied by the server.
    Bitmap(Arc<PointerBitmap>),
}

/// One-shot responder controlling whether an interrupted session proceeds with
/// cookie-based automatic reconnection.
///
/// Dropping this responder without deciding automatically cancels reconnection
/// so closed tabs never hang in a pending reconnect loop.
pub struct AutoReconnectResponder {
    sender: Option<oneshot::Sender<AutoReconnectDecision>>,
}

impl AutoReconnectResponder {
    pub(crate) fn new(sender: oneshot::Sender<AutoReconnectDecision>) -> Self {
        Self {
            sender: Some(sender),
        }
    }

    /// Allows the pending automatic reconnect attempt to proceed.
    pub fn allow(mut self) {
        if let Some(tx) = self.sender.take() {
            let _ = tx.send(AutoReconnectDecision::Continue);
        }
    }

    /// Cancels automatic reconnection and ends the session cleanly.
    pub fn cancel(mut self) {
        if let Some(tx) = self.sender.take() {
            let _ = tx.send(AutoReconnectDecision::Stop);
        }
    }
}

impl Drop for AutoReconnectResponder {
    fn drop(&mut self) {
        if let Some(tx) = self.sender.take() {
            let _ = tx.send(AutoReconnectDecision::Stop);
        }
    }
}

impl fmt::Debug for AutoReconnectResponder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AutoReconnectResponder")
            .field("pending", &self.sender.is_some())
            .finish()
    }
}

/// Commands sent from the UI to a synthetic demo session task.
#[derive(Debug, Clone)]
pub enum SessionCommand {
    /// Request a dynamic remote desktop resize (`MS-RDPEDISP`).
    Resize {
        /// Desired width in physical pixels.
        width: u16,
        /// Desired height in physical pixels.
        height: u16,
    },
    /// Enable or suspend local clipboard sync for this session.
    SetClipboardActive(bool),
    /// Enable or mute audio playback for this session.
    SetAudioEnabled(bool),
    /// Request graceful session disconnect.
    Disconnect,
}

/// Events emitted by a supervised session task back to the UI/GPU thread.
#[derive(Debug)]
pub enum SessionEvent {
    /// Negotiated authentication metadata reported before `Connected`.
    AuthInfo {
        /// Owning tab.
        tab_id: TabId,
        /// Whether TLS enhanced security was negotiated.
        certificate: bool,
        /// Whether Kerberos authenticated the `CredSSP` exchange.
        kerberos: bool,
    },
    /// Session reached live state.
    Connected {
        /// Owning tab.
        tab_id: TabId,
        /// Initial desktop width.
        width: u16,
        /// Initial desktop height.
        height: u16,
    },
    /// Server reported a new framebuffer resolution (after activation or dynamic resize).
    DesktopSizeChanged {
        /// Owning tab.
        tab_id: TabId,
        /// New remote framebuffer width.
        width: u16,
        /// New remote framebuffer height.
        height: u16,
    },
    /// Dirty-rect framebuffer update ready for direct GPU upload.
    Frame {
        /// Owning tab.
        tab_id: TabId,
        /// Validated `0x00RRGGBB` dirty-rect pixels.
        update: DesktopFrameUpdate,
    },
    /// Server updated the remote pointer appearance.
    Pointer {
        /// Owning tab.
        tab_id: TabId,
        /// New remote pointer state.
        pointer: RemotePointer,
    },
    /// Server requested moving the local pointer to remote coordinates `(x, y)`.
    PointerPosition {
        /// Owning tab.
        tab_id: TabId,
        /// Remote X coordinate.
        x: u16,
        /// Remote Y coordinate.
        y: u16,
    },
    /// Server-measured network round-trip latency and bandwidth.
    NetworkStats {
        /// Owning tab.
        tab_id: TabId,
        /// Average RTT in milliseconds.
        rtt_ms: u32,
        /// Estimated bandwidth in kbps, if reported.
        bandwidth_kbps: Option<u32>,
    },
    /// Reports whether the active transport connected through an RD Gateway.
    GatewayStatus {
        /// Owning tab.
        tab_id: TabId,
        /// `true` when traffic traverses an RD Gateway.
        via_gateway: bool,
    },
    /// Server presented an untrusted or changed TLS certificate requiring interactive TOFU approval.
    TlsCertPrompt {
        /// Owning tab.
        tab_id: TabId,
        /// Certificate details and validation reason for display.
        prompt: Box<TlsCertPrompt>,
        /// One-shot responder that unblocks the TLS handshake.
        responder: TlsPromptResponder,
    },
    /// Active session was interrupted and is asking whether to proceed with automatic reconnect.
    AutoReconnecting {
        /// Owning tab.
        tab_id: TabId,
        /// 1-based attempt number.
        attempt: u32,
        /// Maximum configured retry attempts.
        max_attempts: u32,
        /// One-shot responder allowing or cancelling reconnection.
        responder: AutoReconnectResponder,
    },
    /// Cookie-based automatic reconnection succeeded.
    AutoReconnected {
        /// Owning tab.
        tab_id: TabId,
    },
    /// Informational server logon error/warning notification.
    LogonError {
        /// Owning tab.
        tab_id: TabId,
        /// Human-readable server notification summary.
        message: String,
    },
    /// Progress message from a connection broker or server.
    ServerStatus {
        /// Owning tab.
        tab_id: TabId,
        /// Human-readable status text.
        description: String,
    },
    /// Session terminated cleanly.
    Disconnected {
        /// Owning tab.
        tab_id: TabId,
        /// Disconnect reason.
        reason: String,
    },
    /// Session failed during connection or active transport.
    Failed {
        /// Owning tab.
        tab_id: TabId,
        /// Human-readable diagnostic message.
        error: String,
        /// Whether this error indicates authentication/credential rejection (`CredSSP` / access denied).
        auth_error: bool,
    },
}

impl SessionEvent {
    /// Returns the [`TabId`] that emitted this session event.
    pub const fn tab_id(&self) -> TabId {
        match *self {
            Self::AuthInfo { tab_id, .. }
            | Self::Connected { tab_id, .. }
            | Self::DesktopSizeChanged { tab_id, .. }
            | Self::Frame { tab_id, .. }
            | Self::Pointer { tab_id, .. }
            | Self::PointerPosition { tab_id, .. }
            | Self::NetworkStats { tab_id, .. }
            | Self::GatewayStatus { tab_id, .. }
            | Self::TlsCertPrompt { tab_id, .. }
            | Self::AutoReconnecting { tab_id, .. }
            | Self::AutoReconnected { tab_id }
            | Self::LogonError { tab_id, .. }
            | Self::ServerStatus { tab_id, .. }
            | Self::Disconnected { tab_id, .. }
            | Self::Failed { tab_id, .. } => tab_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_dirty_rect_bounds_and_pixel_count() {
        let w = NonZeroU16::new(1280).unwrap();
        let h = NonZeroU16::new(720).unwrap();
        let rect = DirtyRect {
            left: 10,
            top: 20,
            right: 19,
            bottom: 29,
        };
        assert_eq!(rect.width(), Some(10));
        assert_eq!(rect.height(), Some(10));

        let ok = DesktopFrameUpdate::new(vec![0x0011_2233; 100], w, h, rect);
        assert!(ok.is_some());

        // Mismatched pixel count is rejected.
        let bad_len = DesktopFrameUpdate::new(vec![0; 99], w, h, rect);
        assert!(bad_len.is_none());

        // Out-of-bounds rectangle is rejected.
        let oob = DirtyRect {
            left: 1275,
            top: 0,
            right: 1280,
            bottom: 5,
        };
        assert!(DesktopFrameUpdate::new(vec![0; 36], w, h, oob).is_none());
    }

    #[test]
    fn converts_ironrdp_desktop_update_zero_copy() {
        let w = NonZeroU16::new(64).unwrap();
        let h = NonZeroU16::new(32).unwrap();
        let rect = InclusiveRectangle {
            left: 4,
            top: 6,
            right: 13,
            bottom: 15,
        };
        let iron = DesktopUpdate::new(vec![0x00AB_CDEF; 100], w, h, rect).unwrap();
        let frame = DesktopFrameUpdate::from_ironrdp(iron).unwrap();
        assert_eq!(frame.full_width, w);
        assert_eq!(frame.full_height, h);
        assert_eq!(frame.region.left, 4);
        assert_eq!(frame.region.right, 13);
        assert_eq!(frame.pixels.len(), 100);
        assert_eq!(frame.pixels[0], 0x00AB_CDEF);
    }

    #[test]
    fn auto_reconnect_responder_cancels_on_drop() {
        let (tx, mut rx) = oneshot::channel();
        {
            let _responder = AutoReconnectResponder::new(tx);
        }
        assert_eq!(rx.try_recv(), Ok(AutoReconnectDecision::Stop));
    }
}
