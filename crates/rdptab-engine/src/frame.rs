//! Frame update types and session command/event channels shared between
//! `rdptab-engine`, `rdptab-gpu`, and the `rdptab` UI.

use std::num::NonZeroU16;

use rdptab_core::TabId;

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
}

/// Commands sent from the UI to an active session task.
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
#[derive(Debug, Clone)]
pub enum SessionEvent {
    /// Session reached live state.
    Connected {
        /// Owning tab.
        tab_id: TabId,
        /// Initial desktop width.
        width: u16,
        /// Initial desktop height.
        height: u16,
    },
    /// Dirty-rect framebuffer update ready for direct GPU upload.
    Frame {
        /// Owning tab.
        tab_id: TabId,
        /// Validated `0x00RRGGBB` dirty-rect pixels.
        update: DesktopFrameUpdate,
    },
    /// Session terminated cleanly.
    Disconnected {
        /// Owning tab.
        tab_id: TabId,
        /// Disconnect reason.
        reason: String,
    },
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
}
