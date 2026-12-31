//! Keyboard scancode mapping (PC/AT Set-1), mouse/wheel conversion, and
//! viewport-to-remote coordinate math for `RDPTab`.

use egui::{Pos2, Rect, Vec2};
use rdptab_core::{KeyChord, Modifiers, ScaleMode};
use rdptab_engine::{InputOp, MouseButton, MousePosition, Scancode, WheelRotations};
use winit::dpi::PhysicalPosition;
use winit::event::{ElementState, KeyEvent, MouseButton as WinitMouseButton, MouseScrollDelta};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
#[cfg(windows)]
use winit::platform::scancode::PhysicalKeyExtScancode as _;

/// Tracks physical modifier key presses alongside `winit`'s [`ModifiersState`] so
/// `Ctrl+Alt+*` local escape chords remain reliable on Windows layouts where `winit`
/// masks `Ctrl+Alt` as `AltGr`.
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalModifierTracker {
    mask: u8,
}

impl LocalModifierTracker {
    const CTRL_L: u8 = 1 << 0;
    const CTRL_R: u8 = 1 << 1;
    const ALT_L: u8 = 1 << 2;
    const ALT_R: u8 = 1 << 3;
    const SHIFT_L: u8 = 1 << 4;
    const SHIFT_R: u8 = 1 << 5;

    /// Records a physical key press or release if it is a modifier key.
    pub fn on_physical_key(&mut self, key: PhysicalKey, state: ElementState) {
        let bit = match key {
            PhysicalKey::Code(KeyCode::ControlLeft) => Self::CTRL_L,
            PhysicalKey::Code(KeyCode::ControlRight) => Self::CTRL_R,
            PhysicalKey::Code(KeyCode::AltLeft) => Self::ALT_L,
            PhysicalKey::Code(KeyCode::AltRight) => Self::ALT_R,
            PhysicalKey::Code(KeyCode::ShiftLeft) => Self::SHIFT_L,
            PhysicalKey::Code(KeyCode::ShiftRight) => Self::SHIFT_R,
            _ => return,
        };
        match state {
            ElementState::Pressed => self.mask |= bit,
            ElementState::Released => self.mask &= !bit,
        }
    }

    /// Clears all tracked physical modifiers (called on window focus loss).
    pub fn clear(&mut self) {
        self.mask = 0;
    }

    /// Combines physical modifier tracking with `winit`'s [`ModifiersState`].
    pub fn effective(self, state: ModifiersState) -> Modifiers {
        Modifiers {
            ctrl: state.control_key() || (self.mask & (Self::CTRL_L | Self::CTRL_R)) != 0,
            alt: state.alt_key() || (self.mask & (Self::ALT_L | Self::ALT_R)) != 0,
            shift: state.shift_key() || (self.mask & (Self::SHIFT_L | Self::SHIFT_R)) != 0,
        }
    }
}

const SHIFT_LEFT: Scancode = Scancode::from_u8(false, 0x2A);
const CONTROL_LEFT: Scancode = Scancode::from_u8(false, 0x1D);
const ALT_LEFT: Scancode = Scancode::from_u8(false, 0x38);
const LOGO_LEFT: Scancode = Scancode::from_u8(true, 0x5B);

/// Maps a `winit` [`PhysicalKey`] to a local `RDPTab` shortcut chord key.
pub fn map_local_chord_key(key: PhysicalKey) -> Option<KeyChord> {
    match key {
        PhysicalKey::Code(KeyCode::Home) => Some(KeyChord::Home),
        PhysicalKey::Code(KeyCode::ArrowLeft) => Some(KeyChord::ArrowLeft),
        PhysicalKey::Code(KeyCode::ArrowRight) => Some(KeyChord::ArrowRight),
        PhysicalKey::Code(KeyCode::Tab) => Some(KeyChord::Tab),
        PhysicalKey::Code(KeyCode::F11) => Some(KeyChord::F11),
        PhysicalKey::Code(KeyCode::Enter) => Some(KeyChord::Enter),
        PhysicalKey::Code(KeyCode::KeyG) => Some(KeyChord::KeyG),
        PhysicalKey::Code(KeyCode::KeyK) => Some(KeyChord::KeyK),
        PhysicalKey::Code(KeyCode::Comma) => Some(KeyChord::Comma),
        PhysicalKey::Code(KeyCode::Digit1) => Some(KeyChord::Digit(1)),
        PhysicalKey::Code(KeyCode::Digit2) => Some(KeyChord::Digit(2)),
        PhysicalKey::Code(KeyCode::Digit3) => Some(KeyChord::Digit(3)),
        PhysicalKey::Code(KeyCode::Digit4) => Some(KeyChord::Digit(4)),
        PhysicalKey::Code(KeyCode::Digit5) => Some(KeyChord::Digit(5)),
        PhysicalKey::Code(KeyCode::Digit6) => Some(KeyChord::Digit(6)),
        PhysicalKey::Code(KeyCode::Digit7) => Some(KeyChord::Digit(7)),
        PhysicalKey::Code(KeyCode::Digit8) => Some(KeyChord::Digit(8)),
        PhysicalKey::Code(KeyCode::Digit9) => Some(KeyChord::Digit(9)),
        _ => None,
    }
}

/// Modifier keys synchronized via `WindowEvent::ModifiersChanged` rather than `KeyboardInput`.
///
/// On Windows, `winit` hides `AltGr` (`AltRight`) from `ModifiersChanged`, so right Alt is
/// forwarded directly as extended scancode `0xE0 0x38` so international layouts work natively.
pub fn is_modifier(key_code: KeyCode) -> bool {
    #[cfg(windows)]
    if key_code == KeyCode::AltRight {
        return false;
    }

    matches!(
        key_code,
        KeyCode::ShiftLeft
            | KeyCode::ShiftRight
            | KeyCode::ControlLeft
            | KeyCode::ControlRight
            | KeyCode::AltLeft
            | KeyCode::AltRight
            | KeyCode::SuperLeft
            | KeyCode::SuperRight
    )
}

/// Converts a `winit` [`ModifiersState`] into four synchronized RDP modifier operations
/// while preserving a `Win` (`Super`) key held via the low-level OS keyboard grab hook.
pub fn modifier_ops_with_hook(state: ModifiersState, hook_win_held: bool) -> [InputOp; 4] {
    [
        (state.shift_key(), SHIFT_LEFT),
        (state.control_key(), CONTROL_LEFT),
        (state.alt_key(), ALT_LEFT),
        (state.super_key() || hook_win_held, LOGO_LEFT),
    ]
    .map(|(pressed, sc)| {
        if pressed {
            InputOp::KeyPressed(sc)
        } else {
            InputOp::KeyReleased(sc)
        }
    })
}

/// Converts a `winit` [`KeyEvent`] into one or two RDP `FastPath` operations.
pub fn keyboard_ops(event: &KeyEvent) -> Vec<InputOp> {
    let PhysicalKey::Code(key_code) = event.physical_key else {
        return Vec::new();
    };
    if is_modifier(key_code) {
        return Vec::new();
    }
    let Some((scancode, release_only)) = map_key_code(key_code) else {
        return Vec::new();
    };

    match event.state {
        ElementState::Pressed => vec![InputOp::KeyPressed(scancode)],
        ElementState::Released if release_only => vec![
            InputOp::KeyPressed(scancode),
            InputOp::KeyReleased(scancode),
        ],
        ElementState::Released => vec![InputOp::KeyReleased(scancode)],
    }
}

/// Maps a `winit` mouse button event into an RDP [`InputOp`].
pub fn mouse_button_op(state: ElementState, button: WinitMouseButton) -> Option<InputOp> {
    let rdp_button = match button {
        WinitMouseButton::Left => MouseButton::Left,
        WinitMouseButton::Right => MouseButton::Right,
        WinitMouseButton::Middle => MouseButton::Middle,
        WinitMouseButton::Back => MouseButton::X1,
        WinitMouseButton::Forward => MouseButton::X2,
        WinitMouseButton::Other(native) => MouseButton::from_native_button(native)?,
    };
    Some(match state {
        ElementState::Pressed => InputOp::MouseButtonPressed(rdp_button),
        ElementState::Released => InputOp::MouseButtonReleased(rdp_button),
    })
}

/// Maps a `winit` scroll wheel event into RDP [`WheelRotations`] operations.
pub fn wheel_ops(delta: MouseScrollDelta) -> Vec<InputOp> {
    let axes = match delta {
        MouseScrollDelta::LineDelta(dx, dy) => [
            (false, f64::from(dx), f64::from(dx) * 120.0),
            (true, f64::from(dy), f64::from(dy) * 120.0),
        ],
        MouseScrollDelta::PixelDelta(pos) => [(false, pos.x, pos.x), (true, pos.y, pos.y)],
    };

    let mut ops = Vec::with_capacity(2);
    for (is_vertical, raw, units) in axes {
        if raw.abs() > 0.001 {
            #[allow(clippy::cast_possible_truncation)]
            let clamped = units.clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
            if clamped != 0 {
                ops.push(InputOp::WheelRotations(WheelRotations {
                    is_vertical,
                    rotation_units: clamped,
                }));
            }
        }
    }
    ops
}

/// Computes the logical `egui::Rect` where the remote desktop texture is drawn inside `avail`.
pub fn compute_viewport_draw_rect(
    avail: Rect,
    remote_size: (u16, u16),
    scale_mode: ScaleMode,
    pixels_per_point: f32,
) -> Rect {
    let rw = f32::from(remote_size.0.max(1));
    let rh = f32::from(remote_size.1.max(1));
    match scale_mode {
        ScaleMode::FitResize => avail,
        ScaleMode::SmartScale => {
            let aw = avail.width().max(1.0);
            let ah = avail.height().max(1.0);
            let scale = (aw / rw).min(ah / rh);
            let draw_w = (rw * scale).max(1.0);
            let draw_h = (rh * scale).max(1.0);
            let left = avail.left() + (aw - draw_w) * 0.5;
            let top = avail.top() + (ah - draw_h) * 0.5;
            Rect::from_min_size(Pos2::new(left, top), Vec2::new(draw_w, draw_h))
        }
        ScaleMode::OneToOne => {
            let ppp = pixels_per_point.max(0.5);
            let draw_w = rw / ppp;
            let draw_h = rh / ppp;
            let left = if draw_w < avail.width() {
                avail.left() + (avail.width() - draw_w) * 0.5
            } else {
                avail.left()
            };
            let top = if draw_h < avail.height() {
                avail.top() + (avail.height() - draw_h) * 0.5
            } else {
                avail.top()
            };
            Rect::from_min_size(Pos2::new(left, top), Vec2::new(draw_w, draw_h))
        }
    }
}

/// Intersects `draw_rect` with the visible `clip_rect` and returns `(visible_rect, uv_rect)`
/// so GPU blit viewports always remain strictly within the render target even during `1:1` scrolling.
#[must_use]
pub fn compute_visible_blit_and_uv(clip_rect: Rect, draw_rect: Rect) -> Option<(Rect, [f32; 4])> {
    let visible = draw_rect.intersect(clip_rect);
    let dw = draw_rect.width();
    let dh = draw_rect.height();
    if visible.width() < 1.0 || visible.height() < 1.0 || dw < 1.0 || dh < 1.0 {
        return None;
    }
    let u0 = ((visible.left() - draw_rect.left()) / dw).clamp(0.0, 1.0);
    let v0 = ((visible.top() - draw_rect.top()) / dh).clamp(0.0, 1.0);
    let u1 = ((visible.right() - draw_rect.left()) / dw).clamp(0.0, 1.0);
    let v1 = ((visible.bottom() - draw_rect.top()) / dh).clamp(0.0, 1.0);
    Some((visible, [u0, v0, u1, v1]))
}

/// Returns `true` when `draw_rect` renders the remote desktop at 1:1 physical pixel parity
/// (where `FilterMode::Nearest` avoids fractional-pixel `ClearType` softening).
#[must_use]
pub fn is_pixel_exact_match(
    draw_rect: Rect,
    pixels_per_point: f32,
    remote_size: (u16, u16),
) -> bool {
    let ppp = pixels_per_point.max(0.5);
    let phys_w = draw_rect.width() * ppp;
    let phys_h = draw_rect.height() * ppp;
    (phys_w - f32::from(remote_size.0)).abs() <= 1.0
        && (phys_h - f32::from(remote_size.1)).abs() <= 1.0
}

/// Maps a physical window pointer coordinate into remote desktop pixel coordinates if the
/// pointer lies within `draw_rect_logical`.
#[cfg(test)]
pub fn window_pos_to_remote(
    phys_pos: PhysicalPosition<f64>,
    draw_rect_logical: Rect,
    pixels_per_point: f32,
    remote_size: (u16, u16),
) -> Option<MousePosition> {
    window_pos_to_remote_clipped(
        phys_pos,
        draw_rect_logical,
        draw_rect_logical,
        pixels_per_point,
        remote_size,
    )
}

/// Maps a physical pointer coordinate into remote pixels only when inside `visible_clip_logical`,
/// projecting against the full (potentially scrolled) `draw_rect_logical`.
pub fn window_pos_to_remote_clipped(
    phys_pos: PhysicalPosition<f64>,
    visible_clip_logical: Rect,
    draw_rect_logical: Rect,
    pixels_per_point: f32,
    remote_size: (u16, u16),
) -> Option<MousePosition> {
    if remote_size.0 == 0 || remote_size.1 == 0 {
        return None;
    }
    let ppp = f64::from(pixels_per_point.max(0.5));
    let lx = phys_pos.x / ppp;
    let ly = phys_pos.y / ppp;

    if lx < f64::from(visible_clip_logical.left())
        || lx > f64::from(visible_clip_logical.right())
        || ly < f64::from(visible_clip_logical.top())
        || ly > f64::from(visible_clip_logical.bottom())
    {
        return None;
    }

    let min_x = f64::from(draw_rect_logical.left());
    let min_y = f64::from(draw_rect_logical.top());
    let max_x = f64::from(draw_rect_logical.right());
    let max_y = f64::from(draw_rect_logical.bottom());

    if lx < min_x || lx > max_x || ly < min_y || ly > max_y {
        return None;
    }

    let rect_w = (max_x - min_x).max(1.0);
    let rect_h = (max_y - min_y).max(1.0);
    let norm_x = ((lx - min_x) / rect_w).clamp(0.0, 1.0);
    let norm_y = ((ly - min_y) / rect_h).clamp(0.0, 1.0);

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let x = (norm_x * f64::from(remote_size.0))
        .clamp(0.0, f64::from(remote_size.0.saturating_sub(1))) as u16;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let y = (norm_y * f64::from(remote_size.1))
        .clamp(0.0, f64::from(remote_size.1.saturating_sub(1))) as u16;

    Some(MousePosition { x, y })
}

/// Maps a `winit` [`KeyCode`] to a PC/AT Set-1 [`Scancode`] plus a flag indicating
/// release-only make synthesis (used by Windows Korean `Lang1`/`Lang2` keys).
pub fn map_key_code(key_code: KeyCode) -> Option<(Scancode, bool)> {
    #[cfg(windows)]
    if matches!(key_code, KeyCode::Lang1 | KeyCode::Lang2) {
        let native_scancode = PhysicalKey::Code(key_code).to_scancode()?;
        let scancode = Scancode::from_u16(u16::try_from(native_scancode).ok()?);
        return Some((scancode, matches!(native_scancode, 0xE0F1 | 0xE0F2)));
    }

    #[cfg(windows)]
    if key_code == KeyCode::AltRight {
        return Some((Scancode::from_u8(true, 0x38), false));
    }

    Some((map_standard_key_code(key_code)?, false))
}

#[allow(clippy::too_many_lines)]
const fn map_standard_key_code(key_code: KeyCode) -> Option<Scancode> {
    let sc = match key_code {
        KeyCode::Escape => (false, 0x01),
        KeyCode::Digit1 => (false, 0x02),
        KeyCode::Digit2 => (false, 0x03),
        KeyCode::Digit3 => (false, 0x04),
        KeyCode::Digit4 => (false, 0x05),
        KeyCode::Digit5 => (false, 0x06),
        KeyCode::Digit6 => (false, 0x07),
        KeyCode::Digit7 => (false, 0x08),
        KeyCode::Digit8 => (false, 0x09),
        KeyCode::Digit9 => (false, 0x0A),
        KeyCode::Digit0 => (false, 0x0B),
        KeyCode::Minus => (false, 0x0C),
        KeyCode::Equal => (false, 0x0D),
        KeyCode::Backspace => (false, 0x0E),
        KeyCode::Tab => (false, 0x0F),
        KeyCode::KeyQ => (false, 0x10),
        KeyCode::KeyW => (false, 0x11),
        KeyCode::KeyE => (false, 0x12),
        KeyCode::KeyR => (false, 0x13),
        KeyCode::KeyT => (false, 0x14),
        KeyCode::KeyY => (false, 0x15),
        KeyCode::KeyU => (false, 0x16),
        KeyCode::KeyI => (false, 0x17),
        KeyCode::KeyO => (false, 0x18),
        KeyCode::KeyP => (false, 0x19),
        KeyCode::BracketLeft => (false, 0x1A),
        KeyCode::BracketRight => (false, 0x1B),
        KeyCode::Enter => (false, 0x1C),
        KeyCode::KeyA => (false, 0x1E),
        KeyCode::KeyS => (false, 0x1F),
        KeyCode::KeyD => (false, 0x20),
        KeyCode::KeyF => (false, 0x21),
        KeyCode::KeyG => (false, 0x22),
        KeyCode::KeyH => (false, 0x23),
        KeyCode::KeyJ => (false, 0x24),
        KeyCode::KeyK => (false, 0x25),
        KeyCode::KeyL => (false, 0x26),
        KeyCode::Semicolon => (false, 0x27),
        KeyCode::Quote => (false, 0x28),
        KeyCode::Backquote => (false, 0x29),
        KeyCode::Backslash => (false, 0x2B),
        KeyCode::KeyZ => (false, 0x2C),
        KeyCode::KeyX => (false, 0x2D),
        KeyCode::KeyC => (false, 0x2E),
        KeyCode::KeyV => (false, 0x2F),
        KeyCode::KeyB => (false, 0x30),
        KeyCode::KeyN => (false, 0x31),
        KeyCode::KeyM => (false, 0x32),
        KeyCode::Comma => (false, 0x33),
        KeyCode::Period => (false, 0x34),
        KeyCode::Slash => (false, 0x35),
        KeyCode::NumpadMultiply => (false, 0x37),
        KeyCode::Space => (false, 0x39),
        KeyCode::CapsLock => (false, 0x3A),
        KeyCode::F1 => (false, 0x3B),
        KeyCode::F2 => (false, 0x3C),
        KeyCode::F3 => (false, 0x3D),
        KeyCode::F4 => (false, 0x3E),
        KeyCode::F5 => (false, 0x3F),
        KeyCode::F6 => (false, 0x40),
        KeyCode::F7 => (false, 0x41),
        KeyCode::F8 => (false, 0x42),
        KeyCode::F9 => (false, 0x43),
        KeyCode::F10 => (false, 0x44),
        KeyCode::NumLock => (false, 0x45),
        KeyCode::ScrollLock => (false, 0x46),
        KeyCode::Numpad7 => (false, 0x47),
        KeyCode::Numpad8 => (false, 0x48),
        KeyCode::Numpad9 => (false, 0x49),
        KeyCode::NumpadSubtract => (false, 0x4A),
        KeyCode::Numpad4 => (false, 0x4B),
        KeyCode::Numpad5 => (false, 0x4C),
        KeyCode::Numpad6 => (false, 0x4D),
        KeyCode::NumpadAdd => (false, 0x4E),
        KeyCode::Numpad1 => (false, 0x4F),
        KeyCode::Numpad2 => (false, 0x50),
        KeyCode::Numpad3 => (false, 0x51),
        KeyCode::Numpad0 => (false, 0x52),
        KeyCode::NumpadDecimal => (false, 0x53),
        KeyCode::IntlBackslash => (false, 0x56),
        KeyCode::F11 => (false, 0x57),
        KeyCode::F12 => (false, 0x58),
        KeyCode::NumpadEqual => (false, 0x59),
        KeyCode::F13 => (false, 0x64),
        KeyCode::F14 => (false, 0x65),
        KeyCode::F15 => (false, 0x66),
        KeyCode::F16 => (false, 0x67),
        KeyCode::F17 => (false, 0x68),
        KeyCode::F18 => (false, 0x69),
        KeyCode::F19 => (false, 0x6A),
        KeyCode::F20 => (false, 0x6B),
        KeyCode::F21 => (false, 0x6C),
        KeyCode::F22 => (false, 0x6D),
        KeyCode::F23 => (false, 0x6E),
        KeyCode::KanaMode => (false, 0x70),
        KeyCode::Lang2 => (false, 0x71),
        KeyCode::Lang1 => (false, 0x72),
        KeyCode::IntlRo => (false, 0x73),
        KeyCode::F24 => (false, 0x76),
        KeyCode::Lang4 => (false, 0x77),
        KeyCode::Lang3 => (false, 0x78),
        KeyCode::Convert => (false, 0x79),
        KeyCode::NonConvert => (false, 0x7B),
        KeyCode::IntlYen => (false, 0x7D),
        KeyCode::NumpadComma => (false, 0x7E),
        KeyCode::Undo => (true, 0x08),
        KeyCode::Paste => (true, 0x0A),
        KeyCode::MediaTrackPrevious => (true, 0x10),
        KeyCode::MediaTrackNext => (true, 0x19),
        KeyCode::NumpadEnter => (true, 0x1C),
        KeyCode::Cut => (true, 0x17),
        KeyCode::Copy => (true, 0x18),
        KeyCode::AudioVolumeMute => (true, 0x20),
        KeyCode::LaunchApp2 => (true, 0x21),
        KeyCode::MediaPlayPause => (true, 0x22),
        KeyCode::MediaStop => (true, 0x24),
        KeyCode::Eject => (true, 0x2C),
        KeyCode::AudioVolumeDown => (true, 0x2E),
        KeyCode::AudioVolumeUp => (true, 0x30),
        KeyCode::BrowserHome => (true, 0x32),
        KeyCode::NumpadDivide => (true, 0x35),
        KeyCode::PrintScreen => (true, 0x37),
        KeyCode::Help => (true, 0x3B),
        KeyCode::Home => (true, 0x47),
        KeyCode::ArrowUp => (true, 0x48),
        KeyCode::PageUp => (true, 0x49),
        KeyCode::ArrowLeft => (true, 0x4B),
        KeyCode::ArrowRight => (true, 0x4D),
        KeyCode::End => (true, 0x4F),
        KeyCode::ArrowDown => (true, 0x50),
        KeyCode::PageDown => (true, 0x51),
        KeyCode::Insert => (true, 0x52),
        KeyCode::Delete => (true, 0x53),
        KeyCode::ContextMenu => (true, 0x5D),
        KeyCode::Power => (true, 0x5E),
        KeyCode::Sleep => (true, 0x5F),
        KeyCode::WakeUp => (true, 0x63),
        KeyCode::BrowserSearch => (true, 0x65),
        KeyCode::BrowserFavorites => (true, 0x66),
        KeyCode::BrowserRefresh => (true, 0x67),
        KeyCode::BrowserStop => (true, 0x68),
        KeyCode::BrowserForward => (true, 0x69),
        KeyCode::BrowserBack => (true, 0x6A),
        KeyCode::LaunchApp1 => (true, 0x6B),
        KeyCode::LaunchMail => (true, 0x6C),
        KeyCode::MediaSelect => (true, 0x6D),
        _ => return None,
    };
    Some(Scancode::from_u8(sc.0, sc.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_standard_and_extended_scancodes() {
        assert_eq!(
            map_key_code(KeyCode::KeyA),
            Some((Scancode::from_u8(false, 0x1E), false))
        );
        assert_eq!(
            map_key_code(KeyCode::Delete),
            Some((Scancode::from_u8(true, 0x53), false))
        );
        assert_eq!(
            map_key_code(KeyCode::ArrowUp),
            Some((Scancode::from_u8(true, 0x48), false))
        );
    }

    #[test]
    fn smart_scale_preserves_aspect_ratio_and_maps_coordinates() {
        let avail = Rect::from_min_size(Pos2::new(240.0, 60.0), Vec2::new(1000.0, 800.0));
        // 16:9 remote inside 1000x800 => 1000x562.5 centered vertically.
        let draw = compute_viewport_draw_rect(avail, (1920, 1080), ScaleMode::SmartScale, 1.0);
        assert!((draw.width() - 1000.0).abs() < 0.01);
        assert!((draw.height() - 562.5).abs() < 0.01);

        // Pointer over sidebar returns None.
        assert!(
            window_pos_to_remote(PhysicalPosition::new(100.0, 200.0), draw, 1.0, (1920, 1080))
                .is_none()
        );

        // Pointer at center of draw rect maps to center of 1920x1080.
        let center = draw.center();
        let mapped = window_pos_to_remote(
            PhysicalPosition::new(f64::from(center.x), f64::from(center.y)),
            draw,
            1.0,
            (1920, 1080),
        )
        .unwrap();
        assert!((i32::from(mapped.x) - 960).abs() <= 1);
        assert!((i32::from(mapped.y) - 540).abs() <= 1);
    }

    #[test]
    fn physical_modifier_tracker_preserves_ctrl_alt_even_if_winit_clears_it() {
        let mut tracker = LocalModifierTracker::default();
        tracker.on_physical_key(
            PhysicalKey::Code(KeyCode::ControlLeft),
            ElementState::Pressed,
        );
        tracker.on_physical_key(PhysicalKey::Code(KeyCode::AltLeft), ElementState::Pressed);

        // Even with empty winit ModifiersState (e.g. AltGr masking), Ctrl+Alt is still detected.
        let eff = tracker.effective(ModifiersState::empty());
        assert!(eff.ctrl && eff.alt && !eff.shift);

        tracker.on_physical_key(PhysicalKey::Code(KeyCode::AltLeft), ElementState::Released);
        let eff2 = tracker.effective(ModifiersState::empty());
        assert!(eff2.ctrl && !eff2.alt);

        tracker.clear();
        let eff3 = tracker.effective(ModifiersState::empty());
        assert!(!eff3.ctrl && !eff3.alt && !eff3.shift);
    }

    #[test]
    fn visible_blit_uv_and_clipped_pointer_handle_scrolled_one_to_one() {
        let clip = Rect::from_min_size(Pos2::new(260.0, 80.0), Vec2::new(800.0, 600.0));
        // Scrolled right by 200px and down by 100px inside a 1600x1200 remote surface.
        let draw = Rect::from_min_size(Pos2::new(60.0, -20.0), Vec2::new(1600.0, 1200.0));
        let (vis, uv) = compute_visible_blit_and_uv(clip, draw).expect("visible intersection");
        assert_eq!(vis, clip);
        assert!((uv[0] - 200.0 / 1600.0).abs() < 1e-4);
        assert!((uv[1] - 100.0 / 1200.0).abs() < 1e-4);
        assert!((uv[2] - 1000.0 / 1600.0).abs() < 1e-4);
        assert!((uv[3] - 700.0 / 1200.0).abs() < 1e-4);

        // Pointer over sidebar (x=100, inside draw but outside clip) must return None!
        assert!(
            window_pos_to_remote_clipped(
                PhysicalPosition::new(100.0, 200.0),
                clip,
                draw,
                1.0,
                (1600, 1200),
            )
            .is_none()
        );

        // Pointer at top-left of visible clip (260, 80) maps to scrolled remote pixel (200, 100).
        let mapped = window_pos_to_remote_clipped(
            PhysicalPosition::new(260.0, 80.0),
            clip,
            draw,
            1.0,
            (1600, 1200),
        )
        .unwrap();
        assert_eq!((mapped.x, mapped.y), (200, 100));

        assert!(is_pixel_exact_match(draw, 1.0, (1600, 1200)));
        assert!(!is_pixel_exact_match(draw, 1.5, (1600, 1200)));
    }
}
