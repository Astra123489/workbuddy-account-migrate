//! Hand-built gamified widgets: vector icons, 3D chunky buttons, pills, cards,
//! custom checkboxes, segmented controls, progress bars, toasts and modals.
//! All icons are authored vector shapes (no emoji, no faces, no mascots).

use super::theme::*;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Layout, Pos2, Rect, Response, RichText,
    Sense, Stroke, StrokeKind, Ui, Vec2,
};
use std::hash::Hash;
use std::sync::Arc;
use std::time::Instant;

// ---------------------------------------------------------------------------
// Icons
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Logo,
    Dashboard,
    Merge,
    Session,
    Tasks,
    Backups,
    Router,
    Flame,
    Bolt,
    Gem,
    Power,
    Check,
    Close,
    Refresh,
    Play,
    Stop,
    Search,
    Copy,
    Info,
    Book,
    Sliders,
    Shield,
    Warning,
    Clock,
    Folder,
    ArrowRight,
    ChevronDown,
    Sparkle,
    Trophy,
    Target,
    Trash,
    Edit,
    Key,
    Link,
    Database,
    Download,
    Lock,
    Plus,
    Minus,
    Filter,
    Image,
    File,
    Quote,
    Leaf,
    Coin,
}

pub fn draw_icon(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    let w = (rect.width() * 0.105).clamp(1.25, 2.1);
    let p = |x: f32, y: f32| {
        egui::pos2(
            rect.left() + rect.width() * x,
            rect.top() + rect.height() * y,
        )
    };
    let line = |pts: &[(f32, f32)], width: f32, col: Color32| {
        let v: Vec<Pos2> = pts.iter().map(|&(x, y)| p(x, y)).collect();
        painter.add(egui::Shape::line(v, Stroke::new(width, col)));
    };
    let closed = |pts: &[(f32, f32)], width: f32, col: Color32| {
        let v: Vec<Pos2> = pts.iter().map(|&(x, y)| p(x, y)).collect();
        painter.add(egui::Shape::closed_line(v, Stroke::new(width, col)));
    };
    let fill = |pts: &[(f32, f32)], col: Color32| {
        let v: Vec<Pos2> = pts.iter().map(|&(x, y)| p(x, y)).collect();
        painter.add(egui::Shape::convex_polygon(v, col, Stroke::NONE));
    };
    let rrect = |x0: f32, y0: f32, x1: f32, y1: f32, rad: f32, filled: bool, col: Color32| {
        let r = Rect::from_min_max(p(x0, y0), p(x1, y1));
        let radius = CornerRadius::same((rect.width() * rad).max(1.0) as u8);
        if filled {
            painter.rect_filled(r, radius, col);
        } else {
            painter.rect_stroke(r, radius, Stroke::new(w, col), StrokeKind::Inside);
        }
    };
    let circle = |cx: f32, cy: f32, r: f32, filled: bool, col: Color32| {
        let radius = rect.width() * r;
        if filled {
            painter.circle_filled(p(cx, cy), radius, col);
        } else {
            painter.circle_stroke(p(cx, cy), radius, Stroke::new(w, col));
        }
    };
    let arc = |cx: f32, cy: f32, r: f32, from_deg: f32, to_deg: f32, width: f32| {
        let steps = 26;
        let mut pts = Vec::with_capacity(steps + 1);
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let deg = from_deg + (to_deg - from_deg) * t;
            let a = deg.to_radians();
            pts.push(p(cx + r * a.cos(), cy + r * a.sin()));
        }
        painter.add(egui::Shape::line(pts, Stroke::new(width, color)));
    };

    match icon {
        Icon::Logo => {
            closed(&[(0.5, 0.08), (0.9, 0.5), (0.5, 0.92), (0.1, 0.5)], w * 1.15, color);
            line(&[(0.3, 0.52), (0.45, 0.68), (0.72, 0.36)], w * 1.15, color);
        }
        Icon::Dashboard => {
            rrect(0.16, 0.46, 0.35, 0.86, 0.05, true, color);
            rrect(0.4, 0.22, 0.59, 0.86, 0.05, true, color);
            rrect(0.64, 0.36, 0.83, 0.86, 0.05, true, color);
        }
        Icon::Merge => {
            line(&[(0.14, 0.32), (0.82, 0.32)], w, color);
            line(&[(0.64, 0.16), (0.84, 0.32), (0.64, 0.48)], w, color);
            line(&[(0.86, 0.68), (0.18, 0.68)], w, color);
            line(&[(0.36, 0.52), (0.16, 0.68), (0.36, 0.84)], w, color);
        }
        Icon::Session => {
            rrect(0.12, 0.14, 0.88, 0.7, 0.14, false, color);
            line(&[(0.28, 0.7), (0.2, 0.9), (0.44, 0.7)], w, color);
            line(&[(0.28, 0.34), (0.72, 0.34)], w * 0.8, color);
            line(&[(0.28, 0.5), (0.58, 0.5)], w * 0.8, color);
        }
        Icon::Tasks => {
            for y in [0.26f32, 0.5, 0.74] {
                rrect(0.12, y - 0.07, 0.27, y + 0.07, 0.04, true, color);
                line(&[(0.36, y), (0.86, y)], w, color);
            }
        }
        Icon::Backups => {
            rrect(0.12, 0.14, 0.88, 0.38, 0.07, false, color);
            rrect(0.18, 0.38, 0.82, 0.86, 0.06, false, color);
            rrect(0.4, 0.42, 0.6, 0.6, 0.04, true, color);
        }
        Icon::Router => {
            circle(0.2, 0.74, 0.1, false, color);
            circle(0.8, 0.26, 0.1, false, color);
            line(
                &[
                    (0.3, 0.72),
                    (0.46, 0.68),
                    (0.5, 0.56),
                    (0.5, 0.44),
                    (0.56, 0.32),
                    (0.7, 0.27),
                ],
                w,
                color,
            );
        }
        Icon::Flame => {
            fill(&[(0.5, 0.05), (0.72, 0.56), (0.28, 0.56)], color);
            circle(0.5, 0.64, 0.28, true, color);
        }
        Icon::Bolt => {
            fill(&[(0.64, 0.04), (0.16, 0.58), (0.56, 0.58)], color);
            fill(&[(0.36, 0.96), (0.84, 0.42), (0.44, 0.42)], color);
        }
        Icon::Gem => {
            let dark = mix(color, Color32::BLACK, 0.35);
            fill(
                &[(0.5, 0.92), (0.14, 0.38), (0.3, 0.14), (0.7, 0.14), (0.86, 0.38)],
                color,
            );
            line(&[(0.14, 0.38), (0.86, 0.38)], w * 0.7, dark);
            line(&[(0.3, 0.14), (0.42, 0.38), (0.5, 0.92)], w * 0.7, dark);
            line(&[(0.7, 0.14), (0.58, 0.38), (0.5, 0.92)], w * 0.7, dark);
        }
        Icon::Power => {
            arc(0.5, 0.54, 0.3, -55.0, 235.0, w);
            line(&[(0.5, 0.1), (0.5, 0.5)], w, color);
        }
        Icon::Check => {
            line(&[(0.16, 0.54), (0.4, 0.78), (0.86, 0.24)], w * 1.2, color);
        }
        Icon::Close => {
            line(&[(0.2, 0.2), (0.8, 0.8)], w, color);
            line(&[(0.8, 0.2), (0.2, 0.8)], w, color);
        }
        Icon::Refresh => {
            arc(0.5, 0.52, 0.3, 40.0, 330.0, w);
            line(&[(0.58, 0.16), (0.77, 0.34), (0.56, 0.46)], w, color);
        }
        Icon::Play => {
            fill(&[(0.3, 0.16), (0.84, 0.5), (0.3, 0.84)], color);
        }
        Icon::Stop => {
            rrect(0.22, 0.22, 0.78, 0.78, 0.09, true, color);
        }
        Icon::Search => {
            circle(0.43, 0.43, 0.24, false, color);
            line(&[(0.61, 0.61), (0.86, 0.86)], w, color);
        }
        Icon::Copy => {
            rrect(0.32, 0.3, 0.86, 0.86, 0.08, false, color);
            rrect(0.14, 0.14, 0.68, 0.7, 0.08, false, color);
        }
        Icon::Info => {
            circle(0.5, 0.5, 0.36, false, color);
            line(&[(0.5, 0.44), (0.5, 0.7)], w, color);
            circle(0.5, 0.3, 0.05, true, color);
        }
        Icon::Book => {
            line(
                &[(0.5, 0.28), (0.16, 0.2), (0.12, 0.72), (0.5, 0.82)],
                w,
                color,
            );
            line(
                &[(0.5, 0.28), (0.84, 0.2), (0.88, 0.72), (0.5, 0.82)],
                w,
                color,
            );
            line(&[(0.5, 0.28), (0.5, 0.82)], w * 0.8, color);
        }
        Icon::Sliders => {
            for (y, knob) in [(0.26f32, 0.34f32), (0.5, 0.66), (0.74, 0.44)] {
                line(&[(0.14, y), (0.86, y)], w, color);
                circle(knob, y, 0.09, true, color);
            }
        }
        Icon::Shield => {
            closed(
                &[
                    (0.5, 0.06),
                    (0.84, 0.18),
                    (0.84, 0.5),
                    (0.7, 0.76),
                    (0.5, 0.94),
                    (0.3, 0.76),
                    (0.16, 0.5),
                    (0.16, 0.18),
                ],
                w,
                color,
            );
            line(&[(0.34, 0.48), (0.46, 0.62), (0.68, 0.36)], w, color);
        }
        Icon::Warning => {
            closed(&[(0.5, 0.1), (0.92, 0.86), (0.08, 0.86)], w, color);
            line(&[(0.5, 0.36), (0.5, 0.62)], w, color);
            circle(0.5, 0.74, 0.05, true, color);
        }
        Icon::Clock => {
            circle(0.5, 0.5, 0.36, false, color);
            line(&[(0.5, 0.3), (0.5, 0.52), (0.68, 0.62)], w, color);
        }
        Icon::Folder => {
            closed(
                &[
                    (0.1, 0.24),
                    (0.42, 0.24),
                    (0.5, 0.36),
                    (0.9, 0.36),
                    (0.9, 0.82),
                    (0.1, 0.82),
                ],
                w,
                color,
            );
        }
        Icon::ArrowRight => {
            line(&[(0.16, 0.5), (0.82, 0.5)], w, color);
            line(&[(0.62, 0.28), (0.84, 0.5), (0.62, 0.72)], w, color);
        }
        Icon::ChevronDown => {
            line(&[(0.24, 0.38), (0.5, 0.64), (0.76, 0.38)], w, color);
        }
        Icon::Sparkle => {
            fill(&[(0.5, 0.04), (0.62, 0.5), (0.5, 0.96), (0.38, 0.5)], color);
            fill(&[(0.04, 0.5), (0.5, 0.38), (0.96, 0.5), (0.5, 0.62)], color);
        }
        Icon::Trophy => {
            fill(
                &[(0.3, 0.1), (0.7, 0.1), (0.66, 0.46), (0.5, 0.6), (0.34, 0.46)],
                color,
            );
            line(
                &[(0.3, 0.2), (0.16, 0.2), (0.14, 0.36), (0.32, 0.44)],
                w,
                color,
            );
            line(
                &[(0.7, 0.2), (0.84, 0.2), (0.86, 0.36), (0.68, 0.44)],
                w,
                color,
            );
            line(&[(0.5, 0.6), (0.5, 0.8)], w, color);
            rrect(0.3, 0.8, 0.7, 0.92, 0.05, true, color);
        }
        Icon::Target => {
            circle(0.5, 0.5, 0.36, false, color);
            circle(0.5, 0.5, 0.2, false, color);
            circle(0.5, 0.5, 0.07, true, color);
        }
        Icon::Trash => {
            rrect(0.24, 0.3, 0.76, 0.88, 0.06, false, color);
            line(&[(0.14, 0.26), (0.86, 0.26)], w, color);
            line(&[(0.4, 0.26), (0.42, 0.14), (0.58, 0.14), (0.6, 0.26)], w, color);
            line(&[(0.4, 0.44), (0.4, 0.74)], w, color);
            line(&[(0.6, 0.44), (0.6, 0.74)], w, color);
        }
        Icon::Edit => {
            fill(
                &[(0.18, 0.82), (0.24, 0.62), (0.68, 0.18), (0.82, 0.32), (0.38, 0.76)],
                color,
            );
            line(&[(0.18, 0.82), (0.38, 0.76)], w, color);
        }
        Icon::Key => {
            circle(0.28, 0.5, 0.16, false, color);
            line(&[(0.42, 0.5), (0.88, 0.5)], w, color);
            line(&[(0.7, 0.5), (0.7, 0.68)], w, color);
            line(&[(0.82, 0.5), (0.82, 0.64)], w, color);
        }
        Icon::Link => {
            circle(0.34, 0.66, 0.17, false, color);
            circle(0.66, 0.34, 0.17, false, color);
            line(&[(0.45, 0.55), (0.55, 0.45)], w, color);
        }
        Icon::Database => {
            let mut top = Vec::new();
            for i in 0..=16 {
                let a = std::f32::consts::TAU * i as f32 / 16.0;
                top.push((0.5 + 0.32 * a.cos(), 0.26 + 0.11 * a.sin()));
            }
            closed(&top, w, color);
            line(&[(0.18, 0.26), (0.18, 0.74)], w, color);
            line(&[(0.82, 0.26), (0.82, 0.74)], w, color);
            let mut bottom = Vec::new();
            for i in 0..=12 {
                let a = std::f32::consts::PI * i as f32 / 12.0;
                bottom.push((0.5 + 0.32 * a.cos(), 0.74 + 0.11 * a.sin()));
            }
            line(&bottom, w, color);
        }
        Icon::Download => {
            line(&[(0.5, 0.12), (0.5, 0.64)], w, color);
            line(&[(0.3, 0.46), (0.5, 0.66), (0.7, 0.46)], w, color);
            line(
                &[(0.16, 0.8), (0.16, 0.88), (0.84, 0.88), (0.84, 0.8)],
                w,
                color,
            );
        }
        Icon::Lock => {
            rrect(0.2, 0.46, 0.8, 0.88, 0.08, false, color);
            arc(0.5, 0.46, 0.2, 180.0, 360.0, w);
            line(&[(0.3, 0.46), (0.3, 0.4)], w, color);
            line(&[(0.7, 0.46), (0.7, 0.4)], w, color);
            circle(0.5, 0.66, 0.05, true, color);
        }
        Icon::Plus => {
            line(&[(0.5, 0.2), (0.5, 0.8)], w, color);
            line(&[(0.2, 0.5), (0.8, 0.5)], w, color);
        }
        Icon::Minus => {
            line(&[(0.2, 0.5), (0.8, 0.5)], w, color);
        }
        Icon::Filter => {
            closed(
                &[
                    (0.12, 0.2),
                    (0.88, 0.2),
                    (0.58, 0.52),
                    (0.58, 0.86),
                    (0.42, 0.78),
                    (0.42, 0.52),
                ],
                w,
                color,
            );
        }
        Icon::Image => {
            rrect(0.12, 0.2, 0.88, 0.8, 0.1, false, color);
            circle(0.34, 0.38, 0.07, true, color);
            line(
                &[(0.18, 0.7), (0.4, 0.5), (0.56, 0.64), (0.68, 0.54), (0.84, 0.7)],
                w,
                color,
            );
        }
        Icon::File => {
            line(
                &[(0.26, 0.1), (0.58, 0.1), (0.78, 0.3), (0.78, 0.9), (0.26, 0.9), (0.26, 0.1)],
                w,
                color,
            );
            line(&[(0.58, 0.1), (0.58, 0.3), (0.78, 0.3)], w * 0.85, color);
            line(&[(0.38, 0.5), (0.66, 0.5)], w * 0.85, color);
            line(&[(0.38, 0.66), (0.66, 0.66)], w * 0.85, color);
        }
        Icon::Quote => {
            for x in [0.14f32, 0.54] {
                rrect(x, 0.26, x + 0.26, 0.56, 0.08, true, color);
                line(&[(x + 0.06, 0.56), (x + 0.06, 0.68), (x + 0.18, 0.84)], w, color);
            }
        }
        Icon::Leaf => {
            // Free daily quota: a leaf with a centre vein.
            closed(
                &[
                    (0.14, 0.86),
                    (0.16, 0.6),
                    (0.32, 0.34),
                    (0.56, 0.2),
                    (0.86, 0.14),
                    (0.8, 0.44),
                    (0.62, 0.7),
                    (0.36, 0.84),
                ],
                w,
                color,
            );
            line(&[(0.18, 0.82), (0.6, 0.4)], w * 0.85, color);
        }
        Icon::Coin => {
            // Paid credits: a coin with an S-shaped mark.
            circle(0.5, 0.5, 0.38, false, color);
            arc(0.5, 0.42, 0.1, 360.0, 180.0, w * 0.85);
            arc(0.5, 0.58, 0.1, 180.0, 0.0, w * 0.85);
        }
    }
}

// ---------------------------------------------------------------------------
// Brand mark & icon tiles
// ---------------------------------------------------------------------------

pub fn brand_logo(ui: &mut Ui, size: f32) -> Response {
    let lip = 3.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(size, size + lip), Sense::hover());
    if ui.is_rect_visible(rect) {
        let face = Rect::from_min_size(rect.min, Vec2::splat(size));
        let radius = CornerRadius::same((size * 0.28) as u8);
        let painter = ui.painter();
        painter.rect_filled(
            Rect::from_min_size(face.min + Vec2::new(0.0, lip), Vec2::splat(size)),
            radius,
            GREEN_DARK,
        );
        painter.rect_filled(face, radius, GREEN);
        draw_icon(
            painter,
            Rect::from_center_size(face.center(), Vec2::splat(size * 0.54)),
            Icon::Logo,
            Color32::WHITE,
        );
    }
    resp
}

pub fn paint_icon_tile(painter: &egui::Painter, rect: Rect, icon: Icon, accent: Color32) {
    let radius = CornerRadius::same((rect.width() * 0.30).clamp(6.0, 12.0) as u8);
    painter.rect_filled(rect, radius, tint_bg(accent));
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, tint_border(accent)),
        StrokeKind::Inside,
    );
    draw_icon(
        painter,
        Rect::from_center_size(rect.center(), Vec2::splat(rect.width() * 0.52)),
        icon,
        tone_fg(accent),
    );
}

pub fn icon_tile(ui: &mut Ui, icon: Icon, accent: Color32, size: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    if ui.is_rect_visible(rect) {
        paint_icon_tile(ui.painter(), rect, icon, accent);
    }
    resp
}

// ---------------------------------------------------------------------------
// Chunky 3D buttons
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    Primary,
    Secondary,
    Danger,
    Gold,
    Flat,
}

#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonSize {
    Normal,
    Small,
    Tiny,
}

fn quest_button(
    ui: &mut Ui,
    icon: Option<Icon>,
    label: &str,
    kind: ButtonKind,
    size: ButtonSize,
    enabled: bool,
    min_width: f32,
    fixed_width: Option<f32>,
) -> Response {
    // Nori Button sizes: sm 26px / md 32px / lg 38px, radius 10–14, weight 600.
    let (height, pad, fsize, icon_size, radius_n, gap, ledge): (f32, f32, f32, f32, u8, f32, f32) =
        match size {
            ButtonSize::Normal => (34.0, 16.0, 12.5, 14.0, RADIUS_LG, 8.0, 3.0),
            ButtonSize::Small => (29.0, 12.0, 11.5, 13.0, RADIUS_MD, 6.0, 2.0),
            ButtonSize::Tiny => (26.0, 10.0, 11.0, 12.0, RADIUS_MD, 5.0, 2.0),
        };
    let ghost = kind == ButtonKind::Flat;
    let text = label.to_string();
    let font = font_bold(fsize);
    let probe = ui.ctx().fonts_mut(|f| f.layout_no_wrap(text.clone(), font.clone(), Color32::WHITE));
    let content_w = probe.size().x + if icon.is_some() { icon_size + gap } else { 0.0 };
    let width = fixed_width.unwrap_or_else(|| (content_w + pad * 2.0).max(min_width));
    let (ring_pad, ledge_h) = if ghost { (0.0, 0.0) } else { (1.5, ledge) };
    let total_w = width + ring_pad * 2.0;
    let total_h = height + ring_pad + ledge_h;
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(total_w, total_h), sense);
    if ui.is_rect_visible(rect) {
        let hover = enabled && resp.hovered();
        let pressed = enabled && resp.is_pointer_button_down_on();
        let (face_base, hover_bg, press_bg, text_col, ledge_col, ring_col, down_press): (
            Color32,
            Color32,
            Color32,
            Color32,
            Option<Color32>,
            Option<Color32>,
            f32,
        ) = match kind {
            ButtonKind::Primary => (
                GREEN,
                GREEN_HOVER,
                GREEN_HOVER,
                Color32::WHITE,
                Some(GREEN_DARK),
                None,
                3.0,
            ),
            ButtonKind::Secondary => {
                let ring = ring_color(CARD_HI);
                (
                    CARD_HI,
                    CARD_HOVER,
                    NORI_RAISED_PRESS,
                    TEXT,
                    Some(ring),
                    Some(ring),
                    1.5,
                )
            }
            ButtonKind::Danger => (
                DANGER,
                DANGER_DARK,
                DANGER_DARK,
                Color32::WHITE,
                Some(DANGER_DARK),
                None,
                3.0,
            ),
            ButtonKind::Gold => (
                GOLD,
                lighten(GOLD, 0.08),
                GOLD_DARK,
                Color32::from_rgb(24, 19, 8),
                Some(GOLD_DARK),
                None,
                3.0,
            ),
            ButtonKind::Flat => (
                Color32::TRANSPARENT,
                CARD_HI,
                NORI_RAISED_PRESS,
                TEXT_SOFT,
                None,
                None,
                0.0,
            ),
        };
        let (face, text_col, ledge_col, ring_col) = if !enabled {
            let dim = mix(CARD_HI, Color32::WHITE, 0.03);
            (
                dim,
                NORI_TEXT_FAINT,
                if ghost { None } else { Some(mix(CARD_HI, Color32::WHITE, 0.06)) },
                if ghost { None } else { Some(mix(CARD_HI, Color32::WHITE, 0.09)) },
            )
        } else {
            let face = if pressed {
                press_bg
            } else if hover {
                hover_bg
            } else {
                face_base
            };
            let text = if ghost && hover { TEXT } else { text_col };
            (face, text, ledge_col, ring_col)
        };

        let painter = ui.painter();
        let radius = CornerRadius::same(radius_n);
        let down = if pressed { down_press } else { 0.0 };
        let face_rect = Rect::from_min_size(
            Pos2::new(rect.left() + ring_pad, rect.top() + ring_pad + down),
            Vec2::new(width, height),
        );
        if let Some(ring) = ring_col {
            painter.rect_filled(
                face_rect.expand(ring_pad),
                CornerRadius::same(radius_n.saturating_add(2)),
                ring,
            );
        }
        if let Some(ledge_color) = ledge_col {
            if !pressed {
                let ledge_rect = Rect::from_min_size(
                    Pos2::new(face_rect.left(), face_rect.top() + ledge),
                    Vec2::new(width, height),
                );
                painter.rect_filled(ledge_rect, radius, ledge_color);
            }
        }
        painter.rect_filled(face_rect, radius, face);
        if resp.has_focus() {
            let focus_col = if matches!(kind, ButtonKind::Primary | ButtonKind::Danger | ButtonKind::Gold) {
                Color32::WHITE
            } else {
                NORI_ACCENT_SOFT
            };
            painter.rect_stroke(
                face_rect.expand(ring_pad + 2.0),
                CornerRadius::same(radius_n.saturating_add(4)),
                Stroke::new(2.0, focus_col),
                StrokeKind::Outside,
            );
        }
        let mut x = face_rect.center().x - content_w / 2.0;
        if let Some(icon) = icon {
            let ir = Rect::from_center_size(
                Pos2::new(x + icon_size / 2.0, face_rect.center().y),
                Vec2::splat(icon_size),
            );
            draw_icon(painter, ir, icon, text_col);
            x += icon_size + gap;
        }
        if !text.is_empty() {
            let galley = ui.ctx().fonts_mut(|f| f.layout_no_wrap(text, font, text_col));
            painter.galley(
                Pos2::new(x, face_rect.center().y - galley.size().y / 2.0),
                galley,
                text_col,
            );
        }
    }
    resp
}

pub fn btn(ui: &mut Ui, label: &str, kind: ButtonKind, enabled: bool) -> Response {
    quest_button(
        ui,
        None,
        label,
        kind,
        ButtonSize::Normal,
        enabled,
        0.0,
        None,
    )
}

pub fn btn_icon(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    kind: ButtonKind,
    enabled: bool,
) -> Response {
    quest_button(
        ui,
        Some(icon),
        label,
        kind,
        ButtonSize::Normal,
        enabled,
        0.0,
        None,
    )
}

pub fn btn_small(ui: &mut Ui, label: &str, kind: ButtonKind, enabled: bool) -> Response {
    quest_button(
        ui,
        None,
        label,
        kind,
        ButtonSize::Small,
        enabled,
        0.0,
        None,
    )
}

pub fn btn_small_icon(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    kind: ButtonKind,
    enabled: bool,
) -> Response {
    quest_button(
        ui,
        Some(icon),
        label,
        kind,
        ButtonSize::Small,
        enabled,
        0.0,
        None,
    )
}

/// Compact 26px icon button for the top HUD.
pub fn btn_tiny_icon(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    kind: ButtonKind,
    enabled: bool,
) -> Response {
    quest_button(
        ui,
        Some(icon),
        label,
        kind,
        ButtonSize::Tiny,
        enabled,
        0.0,
        None,
    )
}

/// Fixed-width button used for sidebar utility grids and form actions.
pub fn btn_width(
    ui: &mut Ui,
    icon: Option<Icon>,
    label: &str,
    kind: ButtonKind,
    size: ButtonSize,
    enabled: bool,
    width: f32,
) -> Response {
    quest_button(ui, icon, label, kind, size, enabled, 0.0, Some(width))
}

// ---------------------------------------------------------------------------
// Pills / badges
// ---------------------------------------------------------------------------

fn pill_impl(
    ui: &mut Ui,
    icon: Option<Icon>,
    text: &str,
    accent: Color32,
    solid: bool,
) -> Response {
    // Nori Badge / Keycap: 20px tall, 8px horizontal padding, 6px radius,
    // 10px medium text, sentence case.
    let (bg, fg, border) = if solid {
        let fg = if accent == GOLD || accent == ORANGE || accent == GREEN_LIGHT {
            Color32::from_rgb(18, 15, 8)
        } else {
            Color32::WHITE
        };
        (accent, fg, accent)
    } else {
        (tint_bg(accent), tone_fg(accent), tint_border(accent))
    };
    let font = font_bold(10.0);
    let galley = ui.ctx().fonts_mut(|f| f.layout_no_wrap(text.to_string(), font, fg));
    let icon_s = 11.0;
    let gap = 4.0;
    let pad_x = 8.0;
    let h = 20.0;
    let content_w = galley.size().x + if icon.is_some() { icon_s + gap } else { 0.0 };
    let w = (content_w + pad_x * 2.0).max(20.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let radius = CornerRadius::same(RADIUS_SM);
        painter.rect_filled(rect, radius, bg);
        if !solid {
            painter.rect_stroke(
                rect,
                radius,
                Stroke::new(1.0, border),
                StrokeKind::Inside,
            );
        }
        let mut x = rect.center().x - content_w / 2.0;
        if let Some(icon) = icon {
            draw_icon(
                painter,
                Rect::from_center_size(Pos2::new(x + icon_s / 2.0, rect.center().y), Vec2::splat(icon_s)),
                icon,
                fg,
            );
            x += icon_s + gap;
        }
        painter.galley(
            Pos2::new(x, rect.center().y - galley.size().y / 2.0),
            galley,
            fg,
        );
    }
    resp
}

pub fn pill(ui: &mut Ui, text: &str, accent: Color32) -> Response {
    pill_impl(ui, None, text, accent, false)
}

pub fn pill_icon(ui: &mut Ui, icon: Icon, text: &str, accent: Color32) -> Response {
    pill_impl(ui, Some(icon), text, accent, false)
}

pub fn pill_solid(ui: &mut Ui, text: &str, accent: Color32) -> Response {
    pill_impl(ui, None, text, accent, true)
}

// ---------------------------------------------------------------------------
// Cards & headers
// ---------------------------------------------------------------------------

pub fn card_header(ui: &mut Ui, icon: Icon, accent: Color32, title: &str, subtitle: &str) {
    ui.horizontal(|ui| {
        icon_tile(ui, icon, accent, 30.0);
        ui.add_space(2.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(RichText::new(title).font(font_bold(14.5)).color(NORI_TEXT_STRONG));
            if !subtitle.is_empty() {
                ui.add(
                    egui::Label::new(
                        RichText::new(subtitle)
                            .font(font_regular(11.8))
                            .color(MUTED),
                    )
                    .wrap(),
                );
            }
        });
    });
}

pub fn card_header_row(
    ui: &mut Ui,
    icon: Icon,
    accent: Color32,
    title: &str,
    subtitle: &str,
    actions: impl FnOnce(&mut Ui),
) {
    let total_w = ui.available_width();
    let reserve = (total_w * 0.42).clamp(140.0, 320.0);
    let left_w = (total_w - reserve - 12.0).max(160.0);
    ui.horizontal(|ui| {
        icon_tile(ui, icon, accent, 30.0);
        ui.add_space(2.0);
        ui.vertical(|ui| {
            ui.set_max_width((left_w - 40.0).max(100.0));
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(RichText::new(title).font(font_bold(14.5)).color(NORI_TEXT_STRONG));
            if !subtitle.is_empty() {
                ui.add(
                    egui::Label::new(
                        RichText::new(subtitle)
                            .font(font_regular(11.8))
                            .color(MUTED),
                    )
                    .wrap(),
                );
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            actions(ui);
        });
    });
}

pub fn tab_header(
    ui: &mut Ui,
    icon: Icon,
    accent: Color32,
    title: &str,
    subtitle: &str,
    actions: impl FnOnce(&mut Ui),
) {
    ui.horizontal(|ui| {
        icon_tile(ui, icon, accent, 38.0);
        ui.add_space(2.0);
        ui.label(RichText::new(title).font(font_bold(21.0)).color(NORI_TEXT_STRONG));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            actions(ui);
        });
    });
    ui.add_space(2.0);
    ui.add(
        egui::Label::new(
            RichText::new(subtitle)
                .font(font_regular(12.5))
                .color(MUTED),
        )
        .wrap(),
    );
    ui.add_space(12.0);
}

// ---------------------------------------------------------------------------
// Checkbox
// ---------------------------------------------------------------------------

pub fn check_row(ui: &mut Ui, checked: &mut bool, label: &str) -> bool {
    // Nori Checkbox: 18px box, 5px radius, field fill + hairline edge, accent
    // fill and white check mark when selected; 12.5px medium white label.
    let font = font_bold(12.5);
    let wrap = (ui.available_width() - 26.0).max(60.0);
    let probe = ui.ctx().fonts_mut(|f| f.layout(label.to_string(), font.clone(), NORI_TEXT_STRONG, wrap));
    let text_w = probe.size().x;
    let text_h = probe.size().y;
    let h = text_h.max(18.0);
    let width = (26.0 + text_w).min(ui.available_width()).max(26.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, h), Sense::click());
    let changed = resp.clicked();
    if changed {
        *checked = !*checked;
    }
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let box_rect = Rect::from_center_size(
            Pos2::new(rect.left() + 9.0, rect.center().y),
            Vec2::splat(18.0),
        );
        let radius = CornerRadius::same(5);
        let hover = resp.hovered();
        if *checked {
            painter.rect_filled(box_rect, radius, if hover { GREEN_HOVER } else { GREEN });
            draw_icon(
                painter,
                Rect::from_center_size(box_rect.center(), Vec2::splat(12.0)),
                Icon::Check,
                Color32::WHITE,
            );
        } else {
            painter.rect_filled(box_rect, radius, NORI_FIELD);
            painter.rect_stroke(
                box_rect,
                radius,
                Stroke::new(1.0, if hover { NORI_FIELD_FOCUS } else { NORI_MATTE_EDGE_STRONG }),
                StrokeKind::Inside,
            );
        }
        if resp.has_focus() {
            painter.rect_stroke(
                box_rect.expand(2.0),
                CornerRadius::same(7),
                Stroke::new(2.0, NORI_ACCENT_SOFT),
                StrokeKind::Outside,
            );
        }
        let galley = ui.ctx().fonts_mut(|f| f.layout(label.to_string(), font, NORI_TEXT_STRONG, wrap));
        painter.galley(
            Pos2::new(rect.left() + 26.0, rect.center().y - galley.size().y / 2.0),
            galley,
            NORI_TEXT_STRONG,
        );
    }
    changed
}

// ---------------------------------------------------------------------------
// Segmented control
// ---------------------------------------------------------------------------

pub fn segmented(
    ui: &mut Ui,
    id_salt: impl Hash + std::fmt::Debug,
    options: &[(&str, bool)],
    small: bool,
) -> Option<usize> {
    // Nori SegmentedControl: track-coloured container with a ring + ledge, a
    // leaf-green indicator pill behind the selected option, sentence-case text.
    let (opt_h, font_size, pad_x, pad): (f32, f32, f32, f32) = if small {
        (22.0, 11.0, 9.0, 2.0)
    } else {
        (26.0, 11.5, 11.0, 2.0)
    };
    let font = font_bold(font_size);
    let galleys: Vec<Arc<egui::Galley>> = options
        .iter()
        .map(|(label, _)| {
            ui.ctx().fonts_mut(|f| f.layout_no_wrap(label.to_string(), font.clone(), TEXT))
        })
        .collect();
    let widths: Vec<f32> = galleys.iter().map(|g| g.size().x + pad_x * 2.0).collect();
    let inner_gap = 2.0;
    let track_w: f32 = widths.iter().sum::<f32>()
        + inner_gap * (options.len().saturating_sub(1)) as f32
        + pad * 2.0;
    let track_h = opt_h + pad * 2.0;
    let ring_pad = 1.5_f32;
    let ledge = 3.0_f32;
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(track_w + ring_pad * 2.0, track_h + ring_pad + ledge),
        Sense::hover(),
    );
    let painter = ui.painter();
    let track_rect = Rect::from_min_size(
        Pos2::new(rect.left() + ring_pad, rect.top() + ring_pad),
        Vec2::new(track_w, track_h),
    );
    let container_radius = CornerRadius::same(8);
    painter.rect_filled(
        track_rect.expand(ring_pad),
        CornerRadius::same(10),
        NORI_TRACK_RING,
    );
    painter.rect_filled(
        Rect::from_min_size(
            Pos2::new(track_rect.left(), track_rect.top() + ledge),
            track_rect.size(),
        ),
        container_radius,
        NORI_TRACK_RING,
    );
    painter.rect_filled(track_rect, container_radius, NORI_TRACK);

    let mut clicked = None;
    let mut x = track_rect.left() + pad;
    for (i, ((_, selected), width)) in options.iter().zip(widths.iter()).enumerate() {
        let option_rect = Rect::from_min_size(
            Pos2::new(x, track_rect.top() + pad),
            Vec2::new(*width, opt_h),
        );
        let resp = ui.interact(
            option_rect,
            ui.scope_id().with((&id_salt, i)),
            Sense::click(),
        );
        let hover = resp.hovered();
        let radius = CornerRadius::same(RADIUS_SM);
        if *selected {
            painter.rect_filled(option_rect, radius, GREEN);
        } else if hover {
            painter.rect_filled(option_rect, radius, Color32::from_white_alpha(13));
        }
        if resp.has_focus() {
            painter.rect_stroke(
                option_rect.shrink(0.5),
                radius,
                Stroke::new(2.0, if *selected { Color32::WHITE } else { NORI_ACCENT_SOFT }),
                StrokeKind::Inside,
            );
        }
        let color = if *selected {
            Color32::WHITE
        } else if hover {
            TEXT
        } else {
            TEXT_SOFT
        };
        let galley = ui.ctx().fonts_mut(|f| {
            f.layout_no_wrap(options[i].0.to_string(), font.clone(), color)
        });
        painter.galley(
            Pos2::new(
                option_rect.center().x - galley.size().x / 2.0,
                option_rect.center().y - galley.size().y / 2.0,
            ),
            galley,
            color,
        );
        if resp.clicked() {
            clicked = Some(i);
        }
        x += width + inner_gap;
    }
    clicked
}

// ---------------------------------------------------------------------------
// Text input, progress bar, row button, empty state
// ---------------------------------------------------------------------------

pub fn text_input(ui: &mut Ui, value: &mut String, hint: &str, width: f32) -> Response {
    // Nori Input: 34px field with 12px radius, hairline edge, neutral focus ring.
    let width = width.max(40.0);
    let height = 34.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    {
        let painter = ui.painter();
        let radius = CornerRadius::same(RADIUS_LG);
        painter.rect_filled(rect, radius, NORI_FIELD);
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(1.0, NORI_MATTE_EDGE),
            StrokeKind::Inside,
        );
    }
    let inner = Rect::from_min_max(
        rect.min + Vec2::new(10.0, 8.0),
        rect.max - Vec2::new(10.0, 8.0),
    );
    let resp = ui.put(
        inner,
        egui::TextEdit::singleline(value)
            .frame(egui::Frame::NONE)
            .hint_text(RichText::new(hint).font(font_regular(12.5)).color(NORI_TEXT_MUTED))
            .font(font_regular(12.5))
            .text_color(TEXT),
    );
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(RADIUS_LG),
            Stroke::new(1.0, NORI_FIELD_FOCUS),
            StrokeKind::Inside,
        );
    } else if resp.hovered() {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(RADIUS_LG),
            Stroke::new(1.0, NORI_MATTE_EDGE_STRONG),
            StrokeKind::Inside,
        );
    }
    resp
}

pub fn progress_bar(
    ui: &mut Ui,
    id_salt: impl Hash + std::fmt::Debug,
    fraction: f32,
    color: Color32,
    width: f32,
    height: f32,
) {
    // Nori ProgressBar: flat track, fully rounded ends, no border or gloss.
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let id = ui.scope_id().with(("wb_progress", id_salt));
    let frac = ui
        .ctx()
        .animate_value_with_time(id, fraction.clamp(0.0, 1.0), 0.20);
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let radius = CornerRadius::same((height / 2.0).ceil() as u8);
        painter.rect_filled(rect, radius, NORI_TRACK);
        if frac > 0.0 {
            let fw = (rect.width() * frac).max(height).min(rect.width());
            let fill_rect = Rect::from_min_size(rect.min, Vec2::new(fw, height));
            painter.rect_filled(fill_rect, radius, color);
        }
    }
}

pub fn row_button(
    ui: &mut Ui,
    selected: bool,
    label: &str,
    width: f32,
    font: FontId,
) -> Response {
    // Nori sidebar/list item: 9px radius, accent-tint active row, no outline.
    let h = (font.size + 14.0).max(30.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, h), Sense::click());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let hover = resp.hovered();
        let radius = CornerRadius::same(9);
        if selected {
            painter.rect_filled(rect, radius, GREEN_TINT);
        } else if hover {
            painter.rect_filled(rect, radius, CARD_HI);
        }
        if resp.has_focus() {
            painter.rect_stroke(
                rect.expand(1.5),
                CornerRadius::same(10),
                Stroke::new(2.0, NORI_ACCENT_SOFT),
                StrokeKind::Outside,
            );
        }
        let color = if selected {
            GREEN_LIGHT
        } else if hover {
            TEXT
        } else {
            TEXT_SOFT
        };
        let galley = ui.ctx().fonts_mut(|f| f.layout_no_wrap(label.to_string(), font, color));
        let clip = painter.with_clip_rect(rect.shrink(2.0));
        clip.galley(
            Pos2::new(rect.left() + 10.0, rect.center().y - galley.size().y / 2.0),
            galley,
            color,
        );
    }
    resp
}

pub fn empty_state(ui: &mut Ui, icon: Icon, accent: Color32, title: &str, body: &str) {
    // Nori EmptyState: neutral raised icon tile, semibold title, muted description.
    let _ = accent;
    ui.vertical_centered(|ui| {
        ui.add_space(10.0);
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(42.0), Sense::hover());
        if ui.is_rect_visible(rect) {
            let painter = ui.painter();
            painter.rect_filled(rect, CornerRadius::same(RADIUS_LG), CARD_HI);
            draw_icon(
                painter,
                Rect::from_center_size(rect.center(), Vec2::splat(22.0)),
                icon,
                MUTED,
            );
        }
        ui.add_space(4.0);
        ui.label(RichText::new(title).font(font_bold(14.0)).color(NORI_TEXT_STRONG));
        ui.add(
            egui::Label::new(
                RichText::new(body)
                    .font(font_regular(12.5))
                    .color(MUTED),
            )
            .wrap(),
        );
        ui.add_space(8.0);
    });
}

// ---------------------------------------------------------------------------
// Toasts
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Success,
    Error,
    Info,
}

#[derive(Clone)]
pub struct Toast {
    pub id: u64,
    pub title: String,
    pub detail: String,
    pub kind: ToastKind,
    pub created: Instant,
}

/// Draws one toast card.  Returns true when the toast has expired.
pub fn draw_toast(ui: &mut Ui, toast: &Toast) -> bool {
    // Nori Toast: popover surface, 14px radius, strong hairline border, plain
    // tinted icon, medium white title and muted description.
    let age = toast.created.elapsed().as_secs_f32();
    if age > 3.6 {
        return true;
    }
    let fade_in = (age / 0.22).clamp(0.0, 1.0);
    let fade_out = ((3.6 - age) / 0.3).clamp(0.0, 1.0);
    let alpha = (fade_in * fade_out).clamp(0.0, 1.0);
    let ease = 1.0 - (1.0 - fade_in).powi(3);
    let slide = (1.0 - ease) * 24.0;
    let w = 340.0;
    let h = 62.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h + 8.0), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return false;
    }
    let draw_rect = Rect::from_min_size(Pos2::new(rect.left() + slide, rect.top()), Vec2::new(w, h));
    let (accent, icon) = match toast.kind {
        ToastKind::Success => (GREEN_LIGHT, Icon::Check),
        ToastKind::Error => (NORI_DANGER_TEXT, Icon::Warning),
        ToastKind::Info => (NORI_INFO, Icon::Info),
    };
    let fade = |c: Color32| {
        Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (c.a() as f32 * alpha) as u8)
    };
    let painter = ui.painter();
    let radius = CornerRadius::same(RADIUS_XL);
    painter.rect_filled(
        draw_rect.translate(Vec2::new(0.0, 7.0)).expand(2.0),
        CornerRadius::same(18),
        Color32::from_black_alpha((80.0 * alpha) as u8),
    );
    painter.rect_filled(draw_rect, radius, fade(NORI_POPOVER));
    painter.rect_stroke(
        draw_rect,
        radius,
        Stroke::new(
            1.0,
            fade(if toast.kind == ToastKind::Error {
                NORI_DANGER_BORDER
            } else {
                BORDER_HI
            }),
        ),
        StrokeKind::Inside,
    );
    draw_icon(
        painter,
        Rect::from_center_size(Pos2::new(draw_rect.left() + 24.0, draw_rect.top() + 22.0), Vec2::splat(17.0)),
        icon,
        fade(accent),
    );
    painter.text(
        Pos2::new(draw_rect.left() + 42.0, draw_rect.top() + 11.0),
        Align2::LEFT_TOP,
        &toast.title,
        font_bold(12.5),
        fade(NORI_TEXT_STRONG),
    );
    if !toast.detail.is_empty() {
        let galley = ui.ctx().fonts_mut(|f| {
            f.layout(
                toast.detail.clone(),
                font_regular(12.0),
                fade(NORI_TEXT_MUTED),
                w - 60.0,
            )
        });
        painter.galley(
            Pos2::new(draw_rect.left() + 42.0, draw_rect.top() + 30.0),
            galley,
            fade(NORI_TEXT_MUTED),
        );
    }
    false
}

// ---------------------------------------------------------------------------
// Modal helpers
// ---------------------------------------------------------------------------

pub fn modal_backdrop(ctx: &egui::Context) -> bool {
    let screen = ctx.content_rect();
    let mut clicked = false;
    egui::Area::new(egui::Id::unique("wb_modal_backdrop"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(screen.size(), Sense::click_and_drag());
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, Color32::from_black_alpha(184));
            clicked = resp.clicked();
        });
    clicked
}

pub fn modal_frame() -> egui::Frame {
    // Nori Dialog: card surface, 1px border, 24px radius, deep dialog shadow.
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(RADIUS_DIALOG))
        .inner_margin(egui::Margin::same(20))
        .shadow(egui::Shadow {
            offset: [0, 24],
            blur: 70,
            spread: 0,
            color: Color32::from_black_alpha(158),
        })
}

pub fn modal_area<R>(
    ctx: &egui::Context,
    id: &str,
    width: f32,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    egui::Area::new(egui::Id::unique(id))
        .order(egui::Order::Foreground)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            modal_frame()
                .show(ui, |ui| {
                    ui.set_width(width);
                    add(ui)
                })
                .inner
        })
        .inner
}

pub fn modal_header(ui: &mut Ui, icon: Icon, accent: Color32, title: &str, subtitle: &str) {
    ui.horizontal(|ui| {
        icon_tile(ui, icon, accent, 36.0);
        ui.add_space(2.0);
        ui.vertical(|ui| {
            ui.set_max_width((ui.available_width() - 8.0).max(120.0));
            ui.label(RichText::new(title).font(font_bold(19.0)).color(NORI_TEXT_STRONG));
            if !subtitle.is_empty() {
                ui.add(
                    egui::Label::new(
                        RichText::new(subtitle)
                            .font(font_regular(12.5))
                            .color(MUTED),
                    )
                    .wrap(),
                );
            }
        });
    });
    ui.add_space(12.0);
}

// ---------------------------------------------------------------------------
// Tables
// ---------------------------------------------------------------------------

/// Bounded, fixed-height viewport for a table embedded in the scrolling page.
///
/// Allocating the height up front keeps the table's visible size stable while
/// the outer page scrolls; nested scroll areas otherwise shrink as the outer
/// scroll offset grows. `row_count` is used to size the viewport to its rows up
/// to `max_height`.
pub fn table_viewport<R>(
    ui: &mut Ui,
    id_salt: &str,
    row_count: usize,
    max_height: f32,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let wanted = (30.0 + row_count as f32 * 42.0).clamp(96.0, max_height);
    let width = ui.available_width();
    let mut inner: Option<R> = None;
    ui.allocate_ui_with_layout(
        Vec2::new(width, wanted),
        Layout::top_down(Align::Min),
        |ui| {
            egui::ScrollArea::both()
                .id_salt(id_salt)
                .max_height(wanted)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    inner = Some(add(ui));
                });
        },
    );
    inner.expect("table viewport closure must run")
}
