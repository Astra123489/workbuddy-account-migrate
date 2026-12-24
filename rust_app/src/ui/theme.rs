//! Visual language for WorkBuddy Quest: a dark, chunky, Duolingo-inspired
//! gamified theme.  Everything here is tokens and style setup only; widgets
//! live in `widgets.rs`.

use eframe::egui::{self, Color32, FontFamily, FontId, Stroke, TextStyle};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Palette
// ---------------------------------------------------------------------------

pub const BG: Color32 = Color32::from_rgb(9, 14, 8);
pub const BG_DEEP: Color32 = Color32::from_rgb(6, 10, 6);
pub const PANEL: Color32 = Color32::from_rgb(13, 20, 12);
pub const SIDEBAR: Color32 = Color32::from_rgb(12, 18, 11);
pub const CARD: Color32 = Color32::from_rgb(20, 29, 18);
pub const CARD_HI: Color32 = Color32::from_rgb(27, 39, 24);
pub const CARD_HOVER: Color32 = Color32::from_rgb(32, 46, 28);
pub const INSET: Color32 = Color32::from_rgb(11, 17, 10);
pub const BORDER: Color32 = Color32::from_rgb(41, 58, 37);
pub const BORDER_HI: Color32 = Color32::from_rgb(58, 81, 52);

pub const GREEN: Color32 = Color32::from_rgb(88, 204, 2);
pub const GREEN_HOVER: Color32 = Color32::from_rgb(104, 220, 18);
pub const GREEN_LIGHT: Color32 = Color32::from_rgb(137, 226, 25);
pub const GREEN_DARK: Color32 = Color32::from_rgb(62, 155, 0);
pub const GREEN_DEEP: Color32 = Color32::from_rgb(40, 104, 0);
pub const GREEN_TINT: Color32 = Color32::from_rgb(27, 48, 14);
pub const INK: Color32 = Color32::from_rgb(7, 15, 4);

pub const TEXT: Color32 = Color32::from_rgb(240, 247, 236);
pub const TEXT_SOFT: Color32 = Color32::from_rgb(198, 214, 191);
pub const MUTED: Color32 = Color32::from_rgb(139, 159, 132);

pub const DANGER: Color32 = Color32::from_rgb(255, 75, 75);
pub const DANGER_HOVER: Color32 = Color32::from_rgb(255, 98, 98);
pub const DANGER_DARK: Color32 = Color32::from_rgb(190, 42, 42);

pub const GOLD: Color32 = Color32::from_rgb(255, 200, 0);
pub const GOLD_DARK: Color32 = Color32::from_rgb(198, 150, 0);
pub const ORANGE: Color32 = Color32::from_rgb(255, 150, 0);
pub const ORANGE_DARK: Color32 = Color32::from_rgb(196, 108, 0);
pub const BLUE: Color32 = Color32::from_rgb(28, 176, 246);
pub const BLUE_DARK: Color32 = Color32::from_rgb(16, 128, 190);
pub const PURPLE: Color32 = Color32::from_rgb(206, 130, 255);
pub const PURPLE_DARK: Color32 = Color32::from_rgb(148, 82, 205);

pub const HEAT_COLORS: [Color32; 5] = [
    Color32::from_rgb(24, 34, 22),
    Color32::from_rgb(38, 82, 20),
    Color32::from_rgb(58, 134, 8),
    Color32::from_rgb(88, 204, 2),
    Color32::from_rgb(170, 240, 80),
];

// ---------------------------------------------------------------------------
// Type
// ---------------------------------------------------------------------------

pub fn font_regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn font_bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("wb-bold".into()))
}

pub fn font_xbold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("wb-xbold".into()))
}

pub fn font_black(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("wb-black".into()))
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

/// Tinted background for badges and icon tiles built from an accent colour.
pub fn tint_bg(accent: Color32) -> Color32 {
    mix(CARD, accent, 0.16)
}

pub fn tint_border(accent: Color32) -> Color32 {
    mix(CARD, accent, 0.46)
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
        family(&["wb-xbold", "wb-xbold-ext", "wb-bold", "wb-reg"]),
    );
    fonts.families.insert(
        FontFamily::Name("wb-black".into()),
        family(&["wb-black", "wb-black-ext", "wb-xbold", "wb-bold"]),
    );
    ctx.set_fonts(fonts);
}

pub fn configure_style(ctx: &egui::Context) {
    install_fonts(ctx);

    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG;
    visuals.window_fill = CARD;
    visuals.window_stroke = Stroke::new(2.0, BORDER_HI);
    visuals.window_corner_radius = egui::CornerRadius::same(18);
    visuals.menu_corner_radius = egui::CornerRadius::same(14);
    visuals.extreme_bg_color = INSET;
    visuals.faint_bg_color = Color32::from_rgb(24, 35, 22);
    visuals.selection.bg_fill = Color32::from_rgb(46, 94, 18);
    visuals.selection.stroke = Stroke::new(1.5, GREEN_LIGHT);
    visuals.hyperlink_color = GREEN_LIGHT;
    visuals.warn_fg_color = GOLD;
    visuals.error_fg_color = DANGER;
    visuals.window_shadow = egui::Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha(140),
    };
    visuals.popup_shadow = egui::Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(130),
    };

    visuals.widgets.noninteractive.bg_fill = CARD;
    visuals.widgets.noninteractive.weak_bg_fill = CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(2.0, BORDER);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.5, TEXT);
    visuals.widgets.noninteractive.corner_radius = egui::CornerRadius::same(12);

    visuals.widgets.inactive.bg_fill = Color32::from_rgb(37, 54, 33);
    visuals.widgets.inactive.weak_bg_fill = CARD_HI;
    visuals.widgets.inactive.bg_stroke = Stroke::new(2.0, BORDER);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.5, TEXT);
    visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(12);

    visuals.widgets.hovered.bg_fill = CARD_HOVER;
    visuals.widgets.hovered.weak_bg_fill = CARD_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(2.0, GREEN);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.5, TEXT);
    visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(12);

    visuals.widgets.active.bg_fill = GREEN_TINT;
    visuals.widgets.active.weak_bg_fill = GREEN_TINT;
    visuals.widgets.active.bg_stroke = Stroke::new(2.0, GREEN);
    visuals.widgets.active.fg_stroke = Stroke::new(1.5, GREEN_LIGHT);
    visuals.widgets.active.corner_radius = egui::CornerRadius::same(12);

    visuals.widgets.open.bg_fill = CARD_HI;
    visuals.widgets.open.weak_bg_fill = CARD_HI;
    visuals.widgets.open.bg_stroke = Stroke::new(2.0, GREEN);
    visuals.widgets.open.fg_stroke = Stroke::new(1.5, TEXT);
    visuals.widgets.open.corner_radius = egui::CornerRadius::same(12);

    ctx.all_styles_mut(|style| {
        style.visuals = visuals.clone();
        style.spacing.item_spacing = egui::vec2(10.0, 8.0);
        style.spacing.button_padding = egui::vec2(14.0, 8.0);
        style.spacing.interact_size = egui::vec2(40.0, 38.0);
        style.spacing.combo_width = 180.0;
        style.spacing.scroll.bar_width = 8.0;
        style.spacing.scroll.floating = false;
        style.spacing.scroll.foreground_color = false;
        style.spacing.scroll.bar_inner_margin = 1.0;
        style.spacing.scroll.bar_outer_margin = 2.0;
        style.spacing.window_margin = egui::Margin::same(18);
        style.spacing.menu_margin = egui::Margin::same(10);
        style.text_styles.insert(
            TextStyle::Body,
            FontId::new(14.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Button,
            FontId::new(14.0, FontFamily::Name("wb-xbold".into())),
        );
        style.text_styles.insert(
            TextStyle::Small,
            FontId::new(12.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Heading,
            FontId::new(24.0, FontFamily::Name("wb-black".into())),
        );
        style.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(12.0, FontFamily::Monospace),
        );
    });
}

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

/// Chunky rounded content card.  Never nest one card inside another.
pub fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(2.0, BORDER))
        .corner_radius(egui::CornerRadius::same(20))
        .inner_margin(egui::Margin::same(18))
}

/// Recessed well used for tables, code blocks and inputs inside a card.
pub fn inset_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(INSET)
        .stroke(Stroke::new(2.0, BORDER))
        .corner_radius(egui::CornerRadius::same(14))
        .inner_margin(egui::Margin::same(12))
}

/// Small tinted callout strip (not a card): used for hints and warnings.
pub fn callout_frame(accent: Color32) -> egui::Frame {
    egui::Frame::new()
        .fill(mix(CARD, accent, 0.10))
        .stroke(Stroke::new(2.0, mix(CARD, accent, 0.38)))
        .corner_radius(egui::CornerRadius::same(12))
        .inner_margin(egui::Margin::symmetric(12, 8))
}

pub fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let inner_width = (ui.available_width() - 40.0).max(80.0);
    card_frame()
        .show(ui, |ui| {
            ui.set_min_width(inner_width);
            add(ui)
        })
        .inner
}
