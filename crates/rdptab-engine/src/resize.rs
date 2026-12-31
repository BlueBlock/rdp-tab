//! Debounced dynamic display resize controller (`MS-RDPEDISP`).
//!
//! Coalesces rapid window resize or sidebar drag events so only a single
//! `RdpInputEvent::Resize` is sent after the viewport settles.

use std::time::{Duration, Instant};

/// Default debounce window before sending a dynamic remote desktop resize.
pub const DEFAULT_RESIZE_DEBOUNCE: Duration = Duration::from_millis(250);

/// Minimum display dimension accepted by `MS-RDPEDISP` (`200x200`).
pub const MIN_DISPLAY_DIMENSION: u16 = 200;

/// Maximum display dimension accepted by `MS-RDPEDISP` (`8192x8192`).
pub const MAX_DISPLAY_DIMENSION: u16 = 8192;

/// Sanitized dynamic display target ready for `RdpInputEvent::Resize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResizeTarget {
    /// Physical pixel width (clamped to `[200, 8192]` and rounded down to an even number).
    pub width: u16,
    /// Physical pixel height (clamped to `[200, 8192]`).
    pub height: u16,
    /// Desktop scale factor percentage (`100..=500`).
    pub scale_factor: u32,
}

impl ResizeTarget {
    /// Normalizes a requested viewport extent to valid `MS-RDPEDISP` constraints.
    pub fn sanitized(width: u16, height: u16, scale_factor: u32) -> Self {
        let even_width = width.clamp(MIN_DISPLAY_DIMENSION, MAX_DISPLAY_DIMENSION) & !1;
        let clamped_height = height.clamp(MIN_DISPLAY_DIMENSION, MAX_DISPLAY_DIMENSION);
        let clamped_scale = scale_factor.clamp(100, 500);
        Self {
            width: even_width.max(MIN_DISPLAY_DIMENSION),
            height: clamped_height,
            scale_factor: clamped_scale,
        }
    }
}

/// Pure debouncer tracking the active remote desktop size and any pending viewport resize.
#[derive(Debug, Clone)]
pub struct ResizeDebouncer {
    delay: Duration,
    current: ResizeTarget,
    pending: Option<(ResizeTarget, Instant)>,
}

impl ResizeDebouncer {
    /// Creates a debouncer seeded with the initial session desktop dimensions.
    pub fn new(initial: ResizeTarget, delay: Duration) -> Self {
        Self {
            delay,
            current: initial,
            pending: None,
        }
    }

    /// Updates the known server desktop size (for example after activation or server-driven resize).
    pub fn record_server_size(&mut self, width: u16, height: u16) {
        self.current.width = width;
        self.current.height = height;
        if let Some((target, _)) = self.pending
            && target == self.current
        {
            self.pending = None;
        }
    }

    /// Schedules a resize target; redundant requests matching the current desktop size clear
    /// any stale pending resize instead of scheduling a no-op round trip.
    pub fn request(&mut self, target: ResizeTarget, now: Instant) {
        if target == self.current {
            self.pending = None;
            return;
        }
        self.pending = Some((target, now + self.delay));
    }

    /// Returns the instant at which the pending resize should fire, if any.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.pending.map(|(_, deadline)| deadline)
    }

    /// Pops and commits the pending resize once `now` reaches its deadline.
    pub fn take_ready(&mut self, now: Instant) -> Option<ResizeTarget> {
        let (target, deadline) = self.pending?;
        if now < deadline {
            return None;
        }
        self.pending = None;
        if target == self.current {
            return None;
        }
        self.current = target;
        Some(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_width_to_even_and_clamps_bounds() {
        let small = ResizeTarget::sanitized(50, 99, 50);
        assert_eq!(small.width, 200);
        assert_eq!(small.height, 200);
        assert_eq!(small.scale_factor, 100);

        let odd = ResizeTarget::sanitized(1361, 769, 150);
        assert_eq!(odd.width, 1360);
        assert_eq!(odd.height, 769);
        assert_eq!(odd.scale_factor, 150);

        let huge = ResizeTarget::sanitized(12000, 9000, 800);
        assert_eq!(huge.width, 8192);
        assert_eq!(huge.height, 8192);
        assert_eq!(huge.scale_factor, 500);
    }

    #[test]
    fn coalesces_rapid_resizes_and_skips_noops() {
        let t0 = Instant::now();
        let initial = ResizeTarget::sanitized(1280, 720, 100);
        let mut debouncer = ResizeDebouncer::new(initial, Duration::from_millis(250));

        // Same size as current does nothing.
        debouncer.request(initial, t0);
        assert!(debouncer.next_deadline().is_none());

        // Rapid drag sequence resets deadline.
        let r1 = ResizeTarget::sanitized(1400, 800, 100);
        let r2 = ResizeTarget::sanitized(1600, 900, 100);
        debouncer.request(r1, t0);
        debouncer.request(r2, t0 + Duration::from_millis(100));

        assert!(
            debouncer
                .take_ready(t0 + Duration::from_millis(300))
                .is_none()
        );
        assert_eq!(
            debouncer.take_ready(t0 + Duration::from_millis(350)),
            Some(r2)
        );
        assert!(debouncer.next_deadline().is_none());

        // Returning to previous size after commit fires cleanly, whereas repeating r2 is a no-op.
        debouncer.request(r2, t0 + Duration::from_millis(400));
        assert!(debouncer.next_deadline().is_none());
    }
}
