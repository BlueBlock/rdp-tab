//! Cohesive modern Obsidian Dark (default) and Slate Light design system for `RDPTab`.
//!
//! Loads crisp native OS fonts (`Segoe UI Variable` / `Cascadia Mono` on Windows,
//! `SF Pro` / `SF Mono` on macOS) directly from the local filesystem — zero third-party CDNs.

use egui::epaint::Shadow;
use egui::{
    Color32, ColorImage, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin,
    Stroke, TextStyle, TextureHandle, TextureOptions, Vec2, Visuals,
};
use rdptab_platform::SystemTheme;

/// Semantic UI color tokens derived from the active [`SystemTheme`].
#[derive(Debug, Clone, Copy)]
pub struct UiPalette {
    /// Whether the active palette is dark mode.
    pub is_dark: bool,
    /// Deep canvas background behind welcome screen and remote desktops.
    pub canvas_bg: Color32,
    /// Left navigation sidebar fill.
    pub sidebar_bg: Color32,
    /// Primary top tab bar fill.
    pub chrome_bg: Color32,
    /// Secondary per-tab session toolbar fill.
    pub sub_toolbar_bg: Color32,
    /// Elevated card surface (saved host rows, credential cards, home tiles, update cards).
    pub card_bg: Color32,
    /// Hovered card surface.
    pub card_hover_bg: Color32,
    /// Recessed text input / code surface.
    pub input_bg: Color32,
    /// Hairline structural border.
    pub border_subtle: Color32,
    /// Highlighted / interactive border.
    pub border_strong: Color32,
    /// Primary brand cobalt accent.
    pub accent: Color32,
    /// Bright hover state for primary cobalt buttons.
    pub accent_hover: Color32,
    /// Crisp sky highlight for active tab indicators, shortcuts, and badges.
    pub accent_glow: Color32,
    /// Translucent primary pill fill.
    pub accent_soft_bg: Color32,
    /// Live / connected / up-to-date semantic green.
    pub success: Color32,
    /// Translucent emerald pill fill.
    pub success_bg: Color32,
    /// Connecting / update-available semantic amber.
    pub warning: Color32,
    /// Translucent amber pill fill.
    pub warning_bg: Color32,
    /// Failure / destructive semantic rose.
    pub danger: Color32,
    /// Translucent rose pill fill.
    pub danger_bg: Color32,
    /// High-contrast primary foreground text.
    pub text_primary: Color32,
    /// Secondary body/metadata text.
    pub text_secondary: Color32,
    /// Muted hint/caption text.
    pub text_muted: Color32,
}

impl UiPalette {
    /// Returns the semantic color palette for `theme`.
    pub const fn for_theme(theme: SystemTheme) -> Self {
        match theme {
            SystemTheme::Dark => Self::dark(),
            SystemTheme::Light => Self::light(),
        }
    }

    /// Deep Obsidian / Midnight Slate palette (default).
    pub const fn dark() -> Self {
        Self {
            is_dark: true,
            canvas_bg: Color32::from_rgb(9, 13, 21),
            sidebar_bg: Color32::from_rgb(13, 18, 29),
            chrome_bg: Color32::from_rgb(16, 22, 35),
            sub_toolbar_bg: Color32::from_rgb(12, 17, 27),
            card_bg: Color32::from_rgb(20, 28, 43),
            card_hover_bg: Color32::from_rgb(28, 39, 60),
            input_bg: Color32::from_rgb(10, 15, 24),
            border_subtle: Color32::from_rgb(32, 43, 64),
            border_strong: Color32::from_rgb(56, 75, 110),
            accent: Color32::from_rgb(37, 99, 235),
            accent_hover: Color32::from_rgb(59, 130, 246),
            accent_glow: Color32::from_rgb(56, 189, 248),
            accent_soft_bg: Color32::from_rgba_premultiplied(20, 46, 92, 190),
            success: Color32::from_rgb(52, 211, 153),
            success_bg: Color32::from_rgba_premultiplied(12, 64, 48, 195),
            warning: Color32::from_rgb(251, 191, 36),
            warning_bg: Color32::from_rgba_premultiplied(84, 54, 14, 200),
            danger: Color32::from_rgb(248, 113, 113),
            danger_bg: Color32::from_rgba_premultiplied(88, 24, 30, 205),
            text_primary: Color32::from_rgb(241, 245, 249),
            text_secondary: Color32::from_rgb(148, 163, 184),
            text_muted: Color32::from_rgb(100, 116, 139),
        }
    }

    /// Crisp Alabaster / Cool Slate light palette (opt-in toggle).
    pub const fn light() -> Self {
        Self {
            is_dark: false,
            canvas_bg: Color32::from_rgb(241, 245, 249),
            sidebar_bg: Color32::from_rgb(248, 250, 252),
            chrome_bg: Color32::from_rgb(255, 255, 255),
            sub_toolbar_bg: Color32::from_rgb(244, 247, 251),
            card_bg: Color32::from_rgb(255, 255, 255),
            card_hover_bg: Color32::from_rgb(239, 246, 255),
            input_bg: Color32::from_rgb(255, 255, 255),
            border_subtle: Color32::from_rgb(220, 228, 238),
            border_strong: Color32::from_rgb(148, 163, 184),
            accent: Color32::from_rgb(37, 99, 235),
            accent_hover: Color32::from_rgb(29, 78, 216),
            accent_glow: Color32::from_rgb(2, 132, 199),
            accent_soft_bg: Color32::from_rgb(219, 234, 254),
            success: Color32::from_rgb(5, 150, 105),
            success_bg: Color32::from_rgb(209, 250, 229),
            warning: Color32::from_rgb(180, 83, 9),
            warning_bg: Color32::from_rgb(254, 243, 199),
            danger: Color32::from_rgb(220, 38, 38),
            danger_bg: Color32::from_rgb(254, 226, 226),
            text_primary: Color32::from_rgb(15, 23, 42),
            text_secondary: Color32::from_rgb(71, 85, 105),
            text_muted: Color32::from_rgb(100, 116, 139),
        }
    }
}

/// Loads crisp native OS fonts directly from the local filesystem with bundled fallbacks.
pub fn install_native_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    // Prefer static `segoeui.ttf` (~938 KB) over the 1.8 MB variable font `SegUIVar.ttf` so
    // cold startup font parsing and first-frame glyph rasterization stay snappy.
    let proportional_candidates: &[&str] = if cfg!(windows) {
        &[
            r"C:\Windows\Fonts\segoeui.ttf",
            r"C:\Windows\Fonts\SegUIVar.ttf",
        ]
    } else if cfg!(target_os = "macos") {
        &[
            "/System/Library/Fonts/SFNS.ttf",
            "/System/Library/Fonts/Helvetica.ttc",
        ]
    } else {
        &[
            "/usr/share/fonts/truetype/inter/Inter-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ]
    };

    for path in proportional_candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("os_sans".to_owned(), FontData::from_owned(bytes).into());
            if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
                family.insert(0, "os_sans".to_owned());
            }
            break;
        }
    }

    let mono_candidates: &[&str] = if cfg!(windows) {
        &[
            r"C:\Windows\Fonts\CascadiaMono.ttf",
            r"C:\Windows\Fonts\consola.ttf",
        ]
    } else if cfg!(target_os = "macos") {
        &["/System/Library/Fonts/SFNSMono.ttf"]
    } else {
        &[
            "/usr/share/fonts/truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        ]
    };

    for path in mono_candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("os_mono".to_owned(), FontData::from_owned(bytes).into());
            if let Some(family) = fonts.families.get_mut(&FontFamily::Monospace) {
                family.insert(0, "os_mono".to_owned());
            }
            break;
        }
    }

    ctx.set_fonts(fonts);
}

/// Uploads the embedded 64x64 `RDPTab` brand emblem as a smooth GPU-backed `egui` texture.
pub fn load_brand_icon_texture(ctx: &egui::Context) -> TextureHandle {
    let rgba = include_bytes!("../../../packaging/assets/rdptab-64.rgba");
    let img = ColorImage::from_rgba_unmultiplied([64, 64], rgba);
    ctx.load_texture("rdptab_brand_emblem", img, TextureOptions::LINEAR)
}

/// Applies the full custom Obsidian Dark or Slate Light theme, spacing, and typography to `ctx`.
pub fn apply_rdptab_theme(ctx: &egui::Context, theme: SystemTheme) {
    let p = UiPalette::for_theme(theme);
    let mut visuals = if p.is_dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };

    visuals.override_text_color = Some(p.text_primary);
    visuals.weak_text_color = Some(p.text_secondary);
    visuals.hyperlink_color = p.accent_glow;
    visuals.faint_bg_color = p.card_bg;
    visuals.extreme_bg_color = p.input_bg;
    visuals.warn_fg_color = p.warning;
    visuals.error_fg_color = p.danger;
    visuals.panel_fill = p.sidebar_bg;
    visuals.window_fill = p.chrome_bg;
    visuals.window_stroke = Stroke::new(1.0, p.border_subtle);
    visuals.window_corner_radius = CornerRadius::same(12);
    visuals.menu_corner_radius = CornerRadius::same(8);
    visuals.window_shadow = Shadow {
        offset: [0, 10],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(if p.is_dark { 150 } else { 42 }),
    };
    visuals.popup_shadow = Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(if p.is_dark { 130 } else { 36 }),
    };
    visuals.selection.bg_fill = p.accent;
    visuals.selection.stroke = Stroke::new(1.0, p.accent_glow);
    visuals.text_edit_bg_color = Some(p.input_bg);

    visuals.widgets.noninteractive.bg_fill = p.chrome_bg;
    visuals.widgets.noninteractive.weak_bg_fill = p.sidebar_bg;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border_subtle);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text_secondary);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);

    visuals.widgets.inactive.bg_fill = p.card_bg;
    visuals.widgets.inactive.weak_bg_fill = p.card_bg;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border_subtle);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(6);

    visuals.widgets.hovered.bg_fill = p.card_hover_bg;
    visuals.widgets.hovered.weak_bg_fill = p.card_hover_bg;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, p.border_strong);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = p.accent;
    visuals.widgets.active.weak_bg_fill = p.accent;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, p.accent_glow);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.widgets.active.corner_radius = CornerRadius::same(6);
    visuals.widgets.active.expansion = 0.0;

    visuals.widgets.open.bg_fill = p.card_hover_bg;
    visuals.widgets.open.weak_bg_fill = p.card_hover_bg;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, p.accent_glow);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.open.corner_radius = CornerRadius::same(6);

    ctx.set_visuals(visuals);

    ctx.global_style_mut(|style| {
        style.spacing.item_spacing = Vec2::new(8.0, 6.0);
        style.spacing.button_padding = Vec2::new(10.0, 5.0);
        style.spacing.window_margin = Margin::same(16);
        style.spacing.indent = 16.0;
        style.spacing.combo_height = 240.0;
        style.spacing.scroll.bar_width = 7.0;
        style.spacing.scroll.floating = true;
        style.spacing.interact_size.y = 26.0;

        style.text_styles.insert(
            TextStyle::Heading,
            FontId::new(19.0, FontFamily::Proportional),
        );
        style
            .text_styles
            .insert(TextStyle::Body, FontId::new(13.5, FontFamily::Proportional));
        style.text_styles.insert(
            TextStyle::Button,
            FontId::new(13.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(12.5, FontFamily::Monospace),
        );
        style.text_styles.insert(
            TextStyle::Small,
            FontId::new(11.5, FontFamily::Proportional),
        );
    });
}

/// Builds a high-contrast primary action button styled in `RDPTab`'s cobalt accent.
pub fn primary_button(label: impl Into<String>, palette: UiPalette) -> egui::Button<'static> {
    egui::Button::new(
        egui::RichText::new(label.into())
            .color(Color32::WHITE)
            .strong(),
    )
    .fill(palette.accent)
    .stroke(Stroke::new(1.0, palette.accent_hover))
    .corner_radius(CornerRadius::same(6))
}

/// Builds a sleek emerald "ready / success" action button (for example, `Restart to Update`).
pub fn success_button(label: impl Into<String>, palette: UiPalette) -> egui::Button<'static> {
    let fill = if palette.is_dark {
        Color32::from_rgb(5, 150, 105)
    } else {
        Color32::from_rgb(4, 120, 87)
    };
    egui::Button::new(
        egui::RichText::new(label.into())
            .color(Color32::WHITE)
            .strong(),
    )
    .fill(fill)
    .stroke(Stroke::new(1.0, palette.success))
    .corner_radius(CornerRadius::same(6))
}

/// Builds a compact pill badge frame (status tag, version chip, or channel label).
pub fn badge_frame(fill: Color32, stroke_color: Color32) -> egui::Frame {
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, stroke_color))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 2))
}

/// Renders a crisp, transparent-at-rest vector close (`×`) button suited for active
/// accent tab pills (`on_accent = true`) and inactive tabs/cards (`on_accent = false`).
pub fn tab_close_button(ui: &mut egui::Ui, on_accent: bool, palette: UiPalette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::Vec2::splat(18.0), egui::Sense::click());
    let hovered = resp.hovered();
    let pressed = resp.is_pointer_button_down_on();

    let (bg, fg) = if on_accent {
        let bg = if pressed {
            Color32::from_rgba_unmultiplied(255, 255, 255, 72)
        } else if hovered {
            Color32::from_rgba_unmultiplied(255, 255, 255, 42)
        } else {
            Color32::TRANSPARENT
        };
        let fg = if hovered || pressed {
            Color32::WHITE
        } else {
            Color32::from_rgba_unmultiplied(255, 255, 255, 190)
        };
        (bg, fg)
    } else {
        let bg = if pressed {
            Color32::from_rgba_unmultiplied(239, 68, 68, 56)
        } else if hovered {
            Color32::from_rgba_unmultiplied(239, 68, 68, 32)
        } else {
            Color32::TRANSPARENT
        };
        let fg = if hovered || pressed {
            palette.danger
        } else {
            palette.text_muted
        };
        (bg, fg)
    };

    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(4), bg);
    }
    let c = rect.center();
    let r = 3.5;
    let stroke = Stroke::new(1.5, fg);
    ui.painter().line_segment(
        [
            egui::Pos2::new(c.x - r, c.y - r),
            egui::Pos2::new(c.x + r, c.y + r),
        ],
        stroke,
    );
    ui.painter().line_segment(
        [
            egui::Pos2::new(c.x + r, c.y - r),
            egui::Pos2::new(c.x - r, c.y + r),
        ],
        stroke,
    );

    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}
