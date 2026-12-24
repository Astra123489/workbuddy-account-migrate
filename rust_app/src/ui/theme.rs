//! Visual language for WorkBuddy Quest — **Nori UI** theme.
//!
//! Ported from `Astra123489/nori-ui` v0.3.0 (matte dark squircle design
//! system: near-black neutral surfaces, leaf green `#6da34d`, Nunito 500–700,
//! ring + ledge controls).  The historical constant names (`GREEN`, `CARD`,
//! `TEXT`, …) are kept as aliases of the Nori tokens so every tab picks up the
//! new theme without touching business code.

use eframe::egui::{self, Color32, FontFamily, FontId, Stroke, TextStyle};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Nori UI tokens (src/styles/tokens.css)
// ---------------------------------------------------------------------------

// Surfaces, lowest to highest
pub const NORI_BG: Color32 = Color32::from_rgb(8, 9, 8);
pub const NORI_SURFACE: Color32 = Color32::from_rgb(12, 14, 13);
pub const NORI_PANEL: Color32 = Color32::from_rgb(17, 19, 18);
pub const NORI_CARD: Color32 = Color32::from_rgb(21, 24, 22);
pub const NORI_POPOVER: Color32 = Color32::from_rgb(26, 29, 26);
pub const NORI_FIELD: Color32 = Color32::from_rgb(26, 29, 26);
pub const NORI_RAISED: Color32 = Color32::from_rgb(31, 34, 31);
pub const NORI_RAISED_HOVER: Color32 = Color32::from_rgb(42, 46, 42);
pub const NORI_RAISED_PRESS: Color32 = Color32::from_rgb(49, 53, 49);
pub const NORI_TRACK: Color32 = Color32::from_rgb(34, 38, 34);
pub const NORI_INSET: Color32 = Color32::from_rgb(13, 15, 14);

// Lines, rings and edges
pub const NORI_BORDER_SUBTLE: Color32 = Color32::from_rgb(31, 34, 31);
pub const NORI_BORDER: Color32 = Color32::from_rgb(37, 41, 37);
pub const NORI_BORDER_STRONG: Color32 = Color32::from_rgb(58, 63, 57);
pub const NORI_MATTE_EDGE: Color32 = Color32::from_rgba_premultiplied(18, 18, 18, 18);
pub const NORI_MATTE_EDGE_STRONG: Color32 = Color32::from_rgba_premultiplied(31, 31, 31, 31);
pub const NORI_FIELD_FOCUS: Color32 = Color32::from_rgb(113, 119, 110);
pub const NORI_TRACK_RING: Color32 = Color32::from_rgb(77, 82, 77);

// Text, strongest to faintest
pub const NORI_TEXT_STRONG: Color32 = Color32::WHITE;
pub const NORI_TEXT: Color32 = Color32::from_rgb(235, 236, 234);
pub const NORI_TEXT_LABEL: Color32 = Color32::from_rgb(211, 214, 209);
pub const NORI_TEXT_SECONDARY: Color32 = Color32::from_rgb(172, 175, 171);
pub const NORI_TEXT_MUTED: Color32 = Color32::from_rgb(145, 149, 144);
pub const NORI_TEXT_FAINT: Color32 = Color32::from_rgb(111, 116, 110);

// Brand / primary action: leaf green
pub const NORI_ACCENT: Color32 = Color32::from_rgb(109, 163, 77);
pub const NORI_ACCENT_BRIGHT: Color32 = Color32::from_rgb(124, 179, 90);
pub const NORI_ACCENT_HOVER: Color32 = Color32::from_rgb(87, 140, 50);
pub const NORI_ACCENT_DEEP: Color32 = Color32::from_rgb(63, 108, 17);
pub const NORI_ACCENT_SOFT: Color32 = Color32::from_rgb(153, 191, 130);
pub const NORI_ACCENT_TINT: Color32 = Color32::from_rgb(37, 54, 29);
pub const NORI_ACCENT_TINT_DEEP: Color32 = Color32::from_rgb(24, 36, 20);
pub const NORI_ON_ACCENT: Color32 = Color32::WHITE;

// Destructive action
pub const NORI_DANGER: Color32 = Color32::from_rgb(201, 59, 68);
pub const NORI_DANGER_BRIGHT: Color32 = Color32::from_rgb(214, 82, 91);
pub const NORI_DANGER_DARK: Color32 = Color32::from_rgb(154, 43, 50);
pub const NORI_DANGER_TEXT: Color32 = Color32::from_rgb(231, 163, 163);
pub const NORI_DANGER_TINT: Color32 = Color32::from_rgb(74, 31, 31);
pub const NORI_DANGER_BORDER: Color32 = Color32::from_rgb(110, 42, 42);

// Semantic & supporting accents
pub const NORI_INFO: Color32 = Color32::from_rgb(143, 208, 207);
pub const NORI_INFO_BRIGHT: Color32 = Color32::from_rgb(193, 245, 244);
pub const NORI_BLUE: Color32 = Color32::from_rgb(127, 180, 214);
pub const NORI_BLUE_DARK: Color32 = Color32::from_rgb(79, 127, 159);
pub const NORI_GOLD: Color32 = Color32::from_rgb(216, 161, 74);
pub const NORI_GOLD_DARK: Color32 = Color32::from_rgb(138, 100, 35);
pub const NORI_PURPLE: Color32 = Color32::from_rgb(217, 143, 208);
pub const NORI_PURPLE_DARK: Color32 = Color32::from_rgb(143, 79, 136);
pub const NORI_TEAL: Color32 = Color32::from_rgb(111, 183, 179);
pub const NORI_ORANGE: Color32 = Color32::from_rgb(224, 138, 60);
pub const NORI_PINK: Color32 = Color32::from_rgb(230, 161, 196);

// Radii
pub const RADIUS_XS: u8 = 4;
pub const RADIUS_SM: u8 = 6;
pub const RADIUS_MD: u8 = 10;
pub const RADIUS_LG: u8 = 12;
pub const RADIUS_XL: u8 = 14;
pub const RADIUS_2XL: u8 = 16;
pub const RADIUS_POPUP: u8 = 20;
pub const RADIUS_DIALOG: u8 = 24;

// ---------------------------------------------------------------------------
// Legacy aliases mapped onto Nori tokens
// ---------------------------------------------------------------------------

pub const BG: Color32 = NORI_BG;
pub const BG_DEEP: Color32 = Color32::from_rgb(5, 6, 5);
pub const PANEL: Color32 = NORI_PANEL;
pub const SIDEBAR: Color32 = NORI_SURFACE;
pub const CARD: Color32 = NORI_CARD;
pub const CARD_HI: Color32 = NORI_RAISED;
pub const CARD_HOVER: Color32 = NORI_RAISED_HOVER;
pub const INSET: Color32 = NORI_INSET;
pub const BORDER: Color32 = NORI_BORDER;
pub const BORDER_HI: Color32 = NORI_BORDER_STRONG;

pub const GREEN: Color32 = NORI_ACCENT;
pub const GREEN_HOVER: Color32 = NORI_ACCENT_HOVER;
pub const GREEN_LIGHT: Color32 = NORI_ACCENT_SOFT;
pub const GREEN_DARK: Color32 = NORI_ACCENT_DEEP;
pub const GREEN_DEEP: Color32 = Color32::from_rgb(45, 78, 12);
pub const GREEN_TINT: Color32 = NORI_ACCENT_TINT;
pub const INK: Color32 = NORI_ON_ACCENT;

pub const TEXT: Color32 = NORI_TEXT;
pub const TEXT_SOFT: Color32 = NORI_TEXT_SECONDARY;
pub const MUTED: Color32 = NORI_TEXT_MUTED;

pub const DANGER: Color32 = NORI_DANGER;
pub const DANGER_HOVER: Color32 = NORI_DANGER_BRIGHT;
pub const DANGER_DARK: Color32 = NORI_DANGER_DARK;

pub const GOLD: Color32 = NORI_GOLD;
pub const GOLD_DARK: Color32 = NORI_GOLD_DARK;
pub const ORANGE: Color32 = NORI_ORANGE;
pub const ORANGE_DARK: Color32 = Color32::from_rgb(156, 92, 34);
pub const BLUE: Color32 = NORI_BLUE;
pub const BLUE_DARK: Color32 = NORI_BLUE_DARK;
pub const PURPLE: Color32 = NORI_PURPLE;
pub const PURPLE_DARK: Color32 = NORI_PURPLE_DARK;

/// Activity heatmap ramp built from the Nori accent.
pub const HEAT_COLORS: [Color32; 5] = [
    NORI_FIELD,
    Color32::from_rgb(37, 54, 29),
    Color32::from_rgb(63, 108, 17),
    NORI_ACCENT,
    NORI_ACCENT_SOFT,
];

// ---------------------------------------------------------------------------
// Type
// ---------------------------------------------------------------------------

/// Nori keeps weights in the 500–700 band: Regular (body), Bold (labels,
/// buttons, headings, stat values).  The historical helper names stay so the
/// tabs keep working unchanged.
pub fn font_regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn font_bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("wb-bold".into()))
}

pub fn font_xbold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("wb-bold".into()))
}

pub fn font_black(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("wb-bold".into()))
}

pub fn font_mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

/// Blend two colours in sRGB space.
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(lerp(a.r(), b.r()), lerp(a.g(), b.g()), lerp(a.b(), b.b()))
}

/// Nori ring colour: 20% white mixed into the control's own raised fill.
pub fn ring_color(fill: Color32) -> Color32 {
    mix(fill, Color32::WHITE, 0.20)
}

/// Normalise the historical accent variants onto their Nori tone base.
fn tone_base(accent: Color32) -> Color32 {
    if accent == GREEN_LIGHT || accent == GREEN_HOVER || accent == GREEN_DARK || accent == GREEN_DEEP {
        GREEN
    } else if accent == DANGER_HOVER || accent == DANGER_DARK {
        DANGER
    } else if accent == GOLD_DARK {
        GOLD
    } else {
        accent
    }
}

/// Tone background (badge / chip / icon tile): accent mixed 14% into the card.
pub fn tint_bg(accent: Color32) -> Color32 {
    let accent = tone_base(accent);
    if accent == MUTED {
        return NORI_RAISED;
    }
    mix(CARD, accent, 0.14)
}

/// Tone border: accent mixed 30% into the card.
pub fn tint_border(accent: Color32) -> Color32 {
    let accent = tone_base(accent);
    if accent == MUTED {
        return BORDER;
    }
    mix(CARD, accent, 0.30)
}

/// Tone foreground: the soft, readable version of the accent on dark surfaces.
pub fn tone_fg(accent: Color32) -> Color32 {
    let accent = tone_base(accent);
    if accent == MUTED {
        return TEXT_SOFT;
    }
    if accent == DANGER {
        return NORI_DANGER_TEXT;
    }
    mix(accent, Color32::WHITE, 0.22)
}

pub fn lighten(color: Color32, amount: f32) -> Color32 {
    mix(color, Color32::WHITE, amount)
}

pub fn darken(color: Color32, amount: f32) -> Color32 {
    mix(color, Color32::BLACK, amount)
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let mut add = |key: &str, bytes: &'static [u8]| {
        fonts
            .font_data
            .insert(key.to_string(), Arc::new(egui::FontData::from_static(bytes)));
    };
    add("wb-reg", include_bytes!("../../assets/fonts/Nunito-Regular.ttf"));
    add("wb-reg-ext", include_bytes!("../../assets/fonts/Nunito-Regular-Ext.ttf"));
    add("wb-bold", include_bytes!("../../assets/fonts/Nunito-Bold.ttf"));
    add("wb-bold-ext", include_bytes!("../../assets/fonts/Nunito-Bold-Ext.ttf"));
    add("wb-xbold", include_bytes!("../../assets/fonts/Nunito-ExtraBold.ttf"));
    add("wb-xbold-ext", include_bytes!("../../assets/fonts/Nunito-ExtraBold-Ext.ttf"));
    add("wb-black", include_bytes!("../../assets/fonts/Nunito-Black.ttf"));
    add("wb-black-ext", include_bytes!("../../assets/fonts/Nunito-Black-Ext.ttf"));

    let proportional_fallback = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();

    let family = |primary: &[&str]| -> Vec<String> {
        primary
            .iter()
            .map(|s| s.to_string())
            .chain(proportional_fallback.iter().cloned())
            .collect()
    };

    fonts.families.insert(
        FontFamily::Proportional,
        family(&["wb-reg", "wb-reg-ext"]),
    );
    fonts.families.insert(
        FontFamily::Name("wb-bold".into()),
        family(&["wb-bold", "wb-bold-ext", "wb-reg", "wb-reg-ext"]),
    );
    fonts.families.insert(
        FontFamily::Name("wb-xbold".into()),
        family(&["wb-bold", "wb-bold-ext", "wb-reg", "wb-reg-ext"]),
    );
    fonts.families.insert(
        FontFamily::Name("wb-black".into()),
        family(&["wb-bold", "wb-bold-ext", "wb-reg", "wb-reg-ext"]),
    );
    ctx.set_fonts(fonts);
}

pub fn configure_style(ctx: &egui::Context) {
    install_fonts(ctx);

    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG;
    visuals.window_fill = NORI_POPOVER;
    visuals.window_stroke = Stroke::new(1.0, BORDER);
    visuals.window_corner_radius = egui::CornerRadius::same(RADIUS_XL);
    visuals.menu_corner_radius = egui::CornerRadius::same(RADIUS_XL);
    visuals.extreme_bg_color = NORI_FIELD;
    visuals.faint_bg_color = Color32::from_rgb(25, 28, 25);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(109, 163, 77, 112);
    visuals.selection.stroke = Stroke::new(1.0, NORI_ACCENT_SOFT);
    visuals.hyperlink_color = NORI_ACCENT_SOFT;
    visuals.warn_fg_color = GOLD;
    visuals.error_fg_color = DANGER_HOVER;
    visuals.window_shadow = egui::Shadow {
        offset: [0, 18],
        blur: 56,
        spread: 0,
        color: Color32::from_black_alpha(158),
    };
    visuals.popup_shadow = egui::Shadow {
        offset: [0, 12],
        blur: 32,
        spread: 0,
        color: Color32::from_black_alpha(108),
    };

    visuals.widgets.noninteractive.bg_fill = CARD;
    visuals.widgets.noninteractive.weak_bg_fill = CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.2, NORI_TEXT_LABEL);
    visuals.widgets.noninteractive.corner_radius = egui::CornerRadius::same(RADIUS_LG);

    visuals.widgets.inactive.bg_fill = NORI_FIELD;
    visuals.widgets.inactive.weak_bg_fill = NORI_RAISED;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, NORI_MATTE_EDGE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.2, TEXT);
    visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(RADIUS_MD);

    visuals.widgets.hovered.bg_fill = NORI_RAISED_HOVER;
    visuals.widgets.hovered.weak_bg_fill = NORI_RAISED_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, NORI_MATTE_EDGE_STRONG);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.2, NORI_TEXT_STRONG);
    visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(RADIUS_MD);

    visuals.widgets.active.bg_fill = NORI_RAISED_PRESS;
    visuals.widgets.active.weak_bg_fill = NORI_RAISED_PRESS;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, NORI_FIELD_FOCUS);
    visuals.widgets.active.fg_stroke = Stroke::new(1.2, NORI_TEXT_STRONG);
    visuals.widgets.active.corner_radius = egui::CornerRadius::same(RADIUS_MD);

    visuals.widgets.open.bg_fill = NORI_RAISED_HOVER;
    visuals.widgets.open.weak_bg_fill = NORI_RAISED_HOVER;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, BORDER_HI);
    visuals.widgets.open.fg_stroke = Stroke::new(1.2, TEXT);
    visuals.widgets.open.corner_radius = egui::CornerRadius::same(RADIUS_MD);

    ctx.all_styles_mut(|style| {
        style.visuals = visuals.clone();
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(14.0, 7.0);
        style.spacing.interact_size = egui::vec2(40.0, 32.0);
        style.spacing.combo_width = 200.0;
        style.spacing.scroll.bar_width = 6.0;
        style.spacing.scroll.floating = true;
        style.spacing.scroll.foreground_color = false;
        style.spacing.scroll.bar_inner_margin = 2.0;
        style.spacing.scroll.bar_outer_margin = 2.0;
        style.spacing.window_margin = egui::Margin::same(16);
        style.spacing.menu_margin = egui::Margin::same(6);
        style.text_styles.insert(
            TextStyle::Body,
            FontId::new(13.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Button,
            FontId::new(12.5, FontFamily::Name("wb-bold".into())),
        );
        style.text_styles.insert(
            TextStyle::Small,
            FontId::new(11.5, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Heading,
            FontId::new(21.0, FontFamily::Name("wb-bold".into())),
        );
        style.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(11.5, FontFamily::Monospace),
        );
    });
}

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

/// Nori Panel: matte content surface with a hairline border and 16px radius.
pub fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(egui::CornerRadius::same(RADIUS_2XL))
        .inner_margin(egui::Margin::same(16))
}

/// Nori recessed well used for tables, logs and inputs inside a panel.
pub fn inset_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(INSET)
        .stroke(Stroke::new(1.0, NORI_BORDER_SUBTLE))
        .corner_radius(egui::CornerRadius::same(RADIUS_LG))
        .inner_margin(egui::Margin::same(12))
}

/// Nori Alert-style callout strip (not a card): hints and warnings.
pub fn callout_frame(accent: Color32) -> egui::Frame {
    egui::Frame::new()
        .fill(mix(CARD, accent, 0.07))
        .stroke(Stroke::new(1.0, mix(CARD, accent, 0.28)))
        .corner_radius(egui::CornerRadius::same(RADIUS_LG))
        .inner_margin(egui::Margin::symmetric(12, 9))
}

pub fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let inner_width = (ui.available_width() - 34.0).max(80.0);
    card_frame()
        .show(ui, |ui| {
            ui.set_min_width(inner_width);
            add(ui)
        })
        .inner
}
