//! Deterministic dirty-rect test session generator.
//!
//! Exercises the exact `0x00RRGGBB` + `DirtyRect` streaming pipeline and
//! multi-tab `tokio` supervision offline without requiring a remote RDP server.

use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::Duration;

use rdptab_core::TabId;
use tokio::sync::mpsc;

use crate::frame::{DesktopFrameUpdate, DirtyRect, SessionCommand, SessionEvent};
use crate::session::SessionHandle;

/// Spawns a lightweight synthetic dirty-rect session producing a crisp Windows-style
/// gradient desktop plus moving animated partial-rect tiles (`0x00RRGGBB`).
pub fn spawn_demo_session(
    rt: &tokio::runtime::Handle,
    tab_id: TabId,
    seed: u32,
    initial_width: u16,
    initial_height: u16,
    event_tx: mpsc::Sender<SessionEvent>,
    wake_ui: Option<Arc<dyn Fn() + Send + Sync>>,
) -> SessionHandle {
    let (cmd_tx, mut cmd_rx) = mpsc::channel(32);

    rt.spawn(async move {
        let mut width = initial_width.clamp(320, 3840);
        let mut height = initial_height.clamp(240, 2160);
        let notify = |wake: &Option<Arc<dyn Fn() + Send + Sync>>| {
            if let Some(cb) = wake {
                cb();
            }
        };

        if event_tx
            .send(SessionEvent::Connected {
                tab_id,
                width,
                height,
            })
            .await
            .is_err()
        {
            return;
        }
        notify(&wake_ui);

        // Send initial full-frame render.
        if let Some(full) = render_full_backdrop(width, height, seed) {
            if event_tx
                .send(SessionEvent::Frame {
                    tab_id,
                    update: full,
                })
                .await
                .is_err()
            {
                return;
            }
            notify(&wake_ui);
        }

        let mut tick: u32 = 0;
        let mut interval = tokio::time::interval(Duration::from_millis(33));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(SessionCommand::Resize { width: w, height: h }) => {
                            let nw = w.clamp(320, 3840);
                            let nh = h.clamp(240, 2160);
                            if nw != width || nh != height {
                                width = nw;
                                height = nh;
                                if let Some(full) = render_full_backdrop(width, height, seed) {
                                    let _ = event_tx.send(SessionEvent::Frame { tab_id, update: full }).await;
                                    notify(&wake_ui);
                                }
                            }
                        }
                        Some(SessionCommand::SetClipboardActive(_) | SessionCommand::SetAudioEnabled(_)) => {}
                        Some(SessionCommand::Disconnect) | None => {
                            let _ = event_tx.send(SessionEvent::Disconnected {
                                tab_id,
                                reason: "Session closed".to_owned(),
                            }).await;
                            notify(&wake_ui);
                            break;
                        }
                    }
                }
                _ = interval.tick() => {
                    tick = tick.wrapping_add(1);
                    if let Some(patch) = render_dirty_tile(width, height, seed, tick) {
                        match event_tx.try_send(SessionEvent::Frame { tab_id, update: patch }) {
                            Ok(()) => notify(&wake_ui),
                            Err(mpsc::error::TrySendError::Closed(_)) => break,
                            Err(mpsc::error::TrySendError::Full(_)) => {}
                        }
                    }
                }
            }
        }
    });

    SessionHandle::from_demo(cmd_tx)
}

fn render_full_backdrop(width: u16, height: u16, seed: u32) -> Option<DesktopFrameUpdate> {
    let fw = NonZeroU16::new(width)?;
    let fh = NonZeroU16::new(height)?;
    let width_u32 = u32::from(width);
    let height_u32 = u32::from(height);
    let width_usize = usize::from(width);
    let mut pixels = vec![0u32; width_usize * usize::from(height)];

    let accent_r = ((seed.wrapping_mul(67) + 42) % 160) + 40;
    let accent_g = ((seed.wrapping_mul(113) + 95) % 150) + 55;
    let accent_b = ((seed.wrapping_mul(41) + 170) % 80) + 150;

    for row in 0..height_u32 {
        let is_taskbar = row + 40 >= height_u32;
        let fy = (row * 255) / height_u32.max(1);
        for col in 0..width_u32 {
            let color = if is_taskbar {
                0x001A_202C
            } else {
                let fx = (col * 255) / width_u32.max(1);
                let red = ((accent_r * (255 - fy) + 18 * fy) / 255).min(255);
                let green = ((accent_g * (255 - fx) + 28 * fx) / 255).min(255);
                let blue = ((accent_b * (180 + fy / 3)) / 255).min(255);
                (red << 16) | (green << 8) | blue
            };
            pixels[(row as usize) * width_usize + (col as usize)] = color;
        }
    }

    DesktopFrameUpdate::new(pixels, fw, fh, DirtyRect::full(fw, fh))
}

fn render_dirty_tile(width: u16, height: u16, seed: u32, tick: u32) -> Option<DesktopFrameUpdate> {
    let fw = NonZeroU16::new(width)?;
    let fh = NonZeroU16::new(height)?;
    let tile_w: u16 = 96.min(width);
    let tile_h: u16 = 48.min(height.saturating_sub(48).max(16));
    let max_x = width.saturating_sub(tile_w).max(1);
    let max_y = height.saturating_sub(tile_h + 44).max(1);

    let left = u16::try_from((tick.wrapping_mul(9) + seed.wrapping_mul(37)) % u32::from(max_x))
        .unwrap_or(0);
    let top = u16::try_from((tick.wrapping_mul(5) + seed.wrapping_mul(83)) % u32::from(max_y))
        .unwrap_or(0);
    let rect = DirtyRect {
        left,
        top,
        right: left + tile_w - 1,
        bottom: top + tile_h - 1,
    };

    let tw = usize::from(tile_w);
    let th = usize::from(tile_h);
    let mut pixels = vec![0u32; tw * th];
    let pulse = (tick.wrapping_mul(7) % 200) + 55;
    let border = 0x00E2_E8F0;
    let fill = (pulse << 16) | (((255 - pulse) / 2 + 80) << 8) | 0xD8;

    for row in 0..th {
        for col in 0..tw {
            let is_border = col < 2 || row < 2 || col + 2 >= tw || row + 2 >= th;
            pixels[row * tw + col] = if is_border { border } else { fill };
        }
    }

    DesktopFrameUpdate::new(pixels, fw, fh, rect)
}
