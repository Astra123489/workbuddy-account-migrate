//! Inline rich prompt composer for the Prompt Queue tab.
//!
//! Mirrors WorkBuddy's composer (Slate inline `phrase` atoms): the prompt is
//! one text flow with chips — attached files (text files, images) and quoted
//! replies ("Add to conversation") — embedded *inline* in the text.  Text can
//! be typed before/after a chip, hovering a chip turns its icon into a remove
//! cross, and a chip is repositioned by dragging it to another spot in the
//! text (a caret indicator shows where it will drop).  There are no arrow
//! buttons.
//!
//! Document model: `segments` always alternates
//! `Text, Chip, Text, Chip, ..., Text` (both ends are text segments, possibly
//! empty), so the caret is always `(text segment index, byte offset)`.

use super::*;
use crate::prompt_queue::Segment;
use egui::{Pos2, Rect};
use std::sync::Arc;

const CHIP_H: f32 = 23.0;
const CHIP_RADIUS: u8 = 6;
const CHIP_PAD_X: f32 = 7.0;
const CHIP_ICON: f32 = 15.0;
const CHIP_GAP: f32 = 4.0;
const CHIP_MAX_W: f32 = 240.0;
const PAD_X: f32 = 10.0;
const PAD_Y: f32 = 9.0;
const LINE_H: f32 = 28.0;
const DRAG_ALPHA: u8 = 235;

/// Caret position: byte offset inside a text segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Caret {
    pub seg: usize,
    pub offset: usize,
}

impl Caret {
    pub fn start() -> Self {
        Self { seg: 0, offset: 0 }
    }
}

/// An in-progress chip drag.
#[derive(Debug, Clone)]
pub struct DragState {
    /// Segment index of the dragged chip.
    pub chip: usize,
    /// Pointer offset inside the chip when the drag started.
    pub grab: egui::Vec2,
    pub pointer: egui::Pos2,
    /// Where the chip would drop (caret in the document with the chip in place).
    pub drop: Caret,
    pub drop_line: usize,
    pub drop_x: f32,
}

/// Editor state kept across frames by the app.
#[derive(Debug, Clone, Default)]
pub struct EditorState {
    pub caret: Caret,
    pub drag: Option<DragState>,
    pub hover_chip: Option<usize>,
}

pub struct RichInputResponse {
    /// Ctrl+Enter (add the prompt to the queue).
    pub submitted: bool,
}

// ---------------------------------------------------------------------------
// Document helpers (canonical Text/Chip alternation)
// ---------------------------------------------------------------------------

fn text_len(segments: &[Segment], seg: usize) -> usize {
    match segments.get(seg) {
        Some(Segment::Text { text }) => text.len(),
        _ => 0,
    }
}

fn prev_char_boundary(text: &str, offset: usize) -> usize {
    let mut i = offset.min(text.len());
    if i == 0 {
        return 0;
    }
    i -= 1;
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn next_char_boundary(text: &str, offset: usize) -> usize {
    let mut i = offset.min(text.len());
    if i >= text.len() {
        return text.len();
    }
    i += 1;
    while i < text.len() && !text.is_char_boundary(i) {
        i += 1;
    }
    i
}

fn clamp_boundary(text: &str, offset: usize) -> usize {
    let mut o = offset.min(text.len());
    while o > 0 && !text.is_char_boundary(o) {
        o -= 1;
    }
    o
}

/// Force the canonical `Text, Chip, Text, ...` shape (merging adjacent text
/// runs, seeding empty text segments at both ends and between chips).
pub fn canonicalize(segments: &mut Vec<Segment>) {
    let mut out: Vec<Segment> = Vec::new();
    for seg in segments.drain(..) {
        match seg {
            Segment::Text { text } => match out.last_mut() {
                Some(Segment::Text { text: prev }) => prev.push_str(&text),
                _ => out.push(Segment::Text { text }),
            },
            other => {
                if !matches!(out.last(), Some(Segment::Text { .. })) {
                    out.push(Segment::Text {
                        text: String::new(),
                    });
                }
                out.push(other);
                out.push(Segment::Text {
                    text: String::new(),
                });
            }
        }
    }
    if out.is_empty() {
        out.push(Segment::Text {
            text: String::new(),
        });
    }
    if !matches!(out.first(), Some(Segment::Text { .. })) {
        out.insert(
            0,
            Segment::Text {
                text: String::new(),
            },
        );
    }
    if !matches!(out.last(), Some(Segment::Text { .. })) {
        out.push(Segment::Text {
            text: String::new(),
        });
    }
    *segments = out;
}

/// Move a caret that no longer points at a text segment to the nearest one.
pub fn clamp_caret(segments: &[Segment], caret: Caret) -> Caret {
    if let Some(Segment::Text { text }) = segments.get(caret.seg) {
        return Caret {
            seg: caret.seg,
            offset: clamp_boundary(text, caret.offset),
        };
    }
    for (i, seg) in segments.iter().enumerate().rev() {
        if let Segment::Text { text } = seg {
            return Caret {
                seg: i,
                offset: text.len(),
            };
        }
    }
    Caret::start()
}

/// Caret at the end of the document.
pub fn end_caret(segments: &[Segment]) -> Caret {
    for (i, seg) in segments.iter().enumerate().rev() {
        if let Segment::Text { text } = seg {
            return Caret {
                seg: i,
                offset: text.len(),
            };
        }
    }
    Caret::start()
}

/// Insert typed/pasted text at the caret (control characters other than
/// newline/tab are dropped).  Returns the caret after the inserted text.
pub fn insert_text(segments: &mut Vec<Segment>, caret: Caret, text: &str) -> Caret {
    let caret = clamp_caret(segments, caret);
    let clean: String = text
        .chars()
        .filter(|c| *c == '\n' || *c == '\t' || !c.is_control())
        .collect();
    if clean.is_empty() {
        return caret;
    }
    if let Some(Segment::Text { text: t }) = segments.get_mut(caret.seg) {
        let off = clamp_boundary(t, caret.offset);
        t.insert_str(off, &clean);
        Caret {
            seg: caret.seg,
            offset: off + clean.len(),
        }
    } else {
        caret
    }
}

/// Insert a chip at the caret (splitting the text segment) and return the
/// caret right after the new chip.
pub fn insert_chip(segments: &mut Vec<Segment>, caret: Caret, chip: Segment) -> Caret {
    let caret = clamp_caret(segments, caret);
    let Some(Segment::Text { text }) = segments.get(caret.seg) else {
        return caret;
    };
    let off = clamp_boundary(text, caret.offset);
    let before = text[..off].to_string();
    let after = text[off..].to_string();
    segments[caret.seg] = Segment::Text { text: before };
    segments.insert(caret.seg + 1, chip);
    segments.insert(
        caret.seg + 2,
        Segment::Text { text: after },
    );
    Caret {
        seg: caret.seg + 2,
        offset: 0,
    }
}

/// Remove the chip at `chip_idx` (merging the surrounding text) and return
/// the caret where the chip was.
pub fn remove_chip(segments: &mut Vec<Segment>, chip_idx: usize) -> Caret {
    if chip_idx == 0 || chip_idx + 1 >= segments.len() || segments[chip_idx].is_text() {
        return clamp_caret(segments, Caret::start());
    }
    let before = match &segments[chip_idx - 1] {
        Segment::Text { text } => text.clone(),
        _ => String::new(),
    };
    let after = match &segments[chip_idx + 1] {
        Segment::Text { text } => text.clone(),
        _ => String::new(),
    };
    let caret = Caret {
        seg: chip_idx - 1,
        offset: before.len(),
    };
    let mut merged = before;
    merged.push_str(&after);
    segments.splice(
        chip_idx - 1..=chip_idx + 1,
        [Segment::Text { text: merged }],
    );
    caret
}

/// Move the chip at `chip_idx` to the drop caret (expressed in the document
/// that still contains the chip).  Returns the caret after the moved chip.
pub fn move_chip(segments: &mut Vec<Segment>, chip_idx: usize, drop: Caret) -> Caret {
    if chip_idx == 0 || chip_idx + 1 >= segments.len() || segments[chip_idx].is_text() {
        return clamp_caret(segments, drop);
    }
    let drop = clamp_caret(segments, drop);
    let before_len = text_len(segments, chip_idx - 1);
    let adjusted = if drop.seg == chip_idx - 1 {
        Caret {
            seg: chip_idx - 1,
            offset: drop.offset,
        }
    } else if drop.seg == chip_idx + 1 {
        Caret {
            seg: chip_idx - 1,
            offset: before_len + drop.offset,
        }
    } else if drop.seg > chip_idx + 1 {
        Caret {
            seg: drop.seg - 2,
            offset: drop.offset,
        }
    } else {
        drop
    };
    let chip = segments[chip_idx].clone();
    let _ = remove_chip(segments, chip_idx);
    insert_chip(segments, adjusted, chip)
}

/// Plain text of the document (chips omitted).
#[cfg(test)]
fn document_text(segments: &[Segment]) -> String {
    segments
        .iter()
        .filter_map(|s| match s {
            Segment::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

enum ItemKind {
    Char { byte: usize, ch: char, w: f32 },
    Newline { byte: usize },
    /// Zero-width anchor for an empty text segment.
    Mark,
    Chip { label: String, w: f32 },
}

struct Item {
    seg: usize,
    kind: ItemKind,
}

fn item_width(item: &Item) -> f32 {
    match &item.kind {
        ItemKind::Char { w, .. } => *w,
        ItemKind::Chip { w, .. } => *w,
        _ => 0.0,
    }
}

#[derive(Clone)]
struct Line {
    start: usize,
    end: usize,
    anchor: Caret,
    end_caret: Caret,
}

struct Run {
    seg: usize,
    line: usize,
    x: f32,
    /// (byte offset in the text segment, x offset from `x`)
    bounds: Vec<(usize, f32)>,
    galley: Arc<egui::Galley>,
    pos: Pos2,
}

struct MarkPos {
    seg: usize,
    line: usize,
    x: f32,
}

struct PlacedChip {
    seg: usize,
    rect: Rect,
    label: String,
}

struct Layout {
    items: Vec<Item>,
    lines: Vec<Line>,
    runs: Vec<Run>,
    marks: Vec<MarkPos>,
    chips: Vec<PlacedChip>,
    origin: Pos2,
}

fn caret_before_item(segments: &[Segment], item: &Item) -> Caret {
    match &item.kind {
        ItemKind::Char { byte, .. } | ItemKind::Newline { byte } => Caret {
            seg: item.seg,
            offset: *byte,
        },
        ItemKind::Mark => Caret {
            seg: item.seg,
            offset: 0,
        },
        ItemKind::Chip { .. } => {
            let prev = item.seg.saturating_sub(1);
            Caret {
                seg: prev,
                offset: text_len(segments, prev),
            }
        }
    }
}

fn caret_after_item(_segments: &[Segment], item: &Item) -> Caret {
    match &item.kind {
        ItemKind::Char { byte, ch, .. } => Caret {
            seg: item.seg,
            offset: byte + ch.len_utf8(),
        },
        ItemKind::Newline { byte } => Caret {
            seg: item.seg,
            offset: byte + 1,
        },
        ItemKind::Mark => Caret {
            seg: item.seg,
            offset: 0,
        },
        ItemKind::Chip { .. } => Caret {
            seg: item.seg + 1,
            offset: 0,
        },
    }
}

fn fitted_chip_label(ui: &Ui, seg: &Segment, font: &egui::FontId, max_w: f32) -> String {
    let label = seg.chip_label();
    let painter = ui.painter();
    let full = painter.layout_no_wrap(label.clone(), font.clone(), TEXT).size().x;
    if full <= max_w {
        return label;
    }
    let mut chars: Vec<char> = label.chars().collect();
    while chars.len() > 1 {
        chars.pop();
        let mut s: String = chars.iter().collect();
        s.push('\u{2026}');
        let w = painter.layout_no_wrap(s.clone(), font.clone(), TEXT).size().x;
        if w <= max_w {
            return s;
        }
    }
    "\u{2026}".to_string()
}

impl Layout {
    fn line_top(&self, line: usize) -> f32 {
        self.origin.y + line as f32 * LINE_H
    }

    fn chip_at(&self, pos: Pos2) -> Option<&PlacedChip> {
        self.chips.iter().find(|c| c.rect.contains(pos))
    }

    /// Caret nearest to a pointer position inside the editor.
    fn caret_at(&self, segments: &[Segment], pos: Pos2) -> Caret {
        if self.lines.is_empty() {
            return Caret::start();
        }
        let rel = ((pos.y - self.origin.y) / LINE_H).floor();
        let li = (rel.max(0.0) as usize).min(self.lines.len() - 1);
        let line = &self.lines[li];
        let mut x = self.origin.x;
        for k in line.start..line.end {
            let item = &self.items[k];
            let w = item_width(item);
            match &item.kind {
                ItemKind::Char { byte, .. } => {
                    if pos.x < x + w * 0.5 {
                        return Caret {
                            seg: item.seg,
                            offset: *byte,
                        };
                    }
                    x += w;
                }
                ItemKind::Chip { .. } => {
                    if pos.x < x + w * 0.5 {
                        return caret_before_item(segments, item);
                    }
                    x += w;
                }
                ItemKind::Mark => {
                    if pos.x <= x + 1.5 {
                        return Caret {
                            seg: item.seg,
                            offset: 0,
                        };
                    }
                }
                ItemKind::Newline { .. } => {}
            }
        }
        line.end_caret
    }

    /// Visual (line, x) of a caret.
    fn caret_pos(&self, caret: Caret) -> (usize, f32) {
        for m in &self.marks {
            if m.seg == caret.seg {
                return (m.line, m.x);
            }
        }
        for r in &self.runs {
            if r.seg != caret.seg {
                continue;
            }
            for (byte, dx) in &r.bounds {
                if *byte == caret.offset {
                    return (r.line, r.x + *dx);
                }
            }
        }
        (0, self.origin.x)
    }
}

fn build_layout(
    ui: &Ui,
    segments: &[Segment],
    origin: Pos2,
    inner_w: f32,
    text_font: &egui::FontId,
    chip_font: &egui::FontId,
) -> Layout {
    let ctx = ui.ctx().clone();
    let mut items: Vec<Item> = Vec::new();
    for (si, seg) in segments.iter().enumerate() {
        match seg {
            Segment::Text { text } => {
                if text.is_empty() {
                    items.push(Item {
                        seg: si,
                        kind: ItemKind::Mark,
                    });
                    continue;
                }
                for (byte, ch) in text.char_indices() {
                    if ch == '\n' {
                        items.push(Item {
                            seg: si,
                            kind: ItemKind::Newline { byte },
                        });
                    } else {
                        let w = ctx.fonts_mut(|f| f.glyph_width(text_font, ch));
                        items.push(Item {
                            seg: si,
                            kind: ItemKind::Char { byte, ch, w },
                        });
                    }
                }
            }
            other => {
                let max_label = (inner_w - (CHIP_PAD_X * 2.0 + CHIP_ICON + CHIP_GAP))
                    .min(CHIP_MAX_W - (CHIP_PAD_X * 2.0 + CHIP_ICON + CHIP_GAP))
                    .max(24.0);
                let label = fitted_chip_label(ui, other, chip_font, max_label);
                let label_w = ui
                    .painter()
                    .layout_no_wrap(label.clone(), chip_font.clone(), TEXT)
                    .size()
                    .x;
                let w = (CHIP_PAD_X * 2.0 + CHIP_ICON + CHIP_GAP + label_w).min(inner_w);
                items.push(Item {
                    seg: si,
                    kind: ItemKind::Chip { label, w },
                });
            }
        }
    }

    // --- wrap items into lines
    let mut lines: Vec<Line> = Vec::new();
    let mut line_start = 0usize;
    let mut x = 0.0f32;
    let mut anchor = Caret::start();
    let mut i = 0usize;
    let n = items.len();
    while i < n {
        match &items[i].kind {
            ItemKind::Newline { byte } => {
                let end_caret = if i > line_start {
                    caret_after_item(segments, &items[i - 1])
                } else {
                    anchor
                };
                lines.push(Line {
                    start: line_start,
                    end: i,
                    anchor,
                    end_caret,
                });
                let byte = *byte;
                i += 1;
                line_start = i;
                x = 0.0;
                anchor = Caret {
                    seg: items[i - 1].seg,
                    offset: byte + 1,
                };
            }
            _ => {
                let w = item_width(&items[i]);
                if x + w > inner_w && i > line_start {
                    let mut brk: Option<usize> = None;
                    let mut j = i;
                    while j > line_start {
                        j -= 1;
                        let is_break = match &items[j].kind {
                            ItemKind::Char { ch, .. } => *ch == ' ',
                            ItemKind::Chip { .. } => true,
                            _ => false,
                        };
                        if is_break {
                            brk = Some(j + 1);
                            break;
                        }
                    }
                    let break_at = match brk {
                        Some(k) if k < i => k,
                        _ => i,
                    };
                    let end_caret = if break_at > line_start {
                        caret_after_item(segments, &items[break_at - 1])
                    } else {
                        anchor
                    };
                    lines.push(Line {
                        start: line_start,
                        end: break_at,
                        anchor,
                        end_caret,
                    });
                    line_start = break_at;
                    x = 0.0;
                    anchor = caret_before_item(segments, &items[break_at]);
                    continue;
                }
                x += w;
                i += 1;
            }
        }
    }
    let end_caret = if line_start < n {
        caret_after_item(segments, &items[n - 1])
    } else {
        anchor
    };
    lines.push(Line {
        start: line_start,
        end: n,
        anchor,
        end_caret,
    });

    // --- place runs, chips and marks
    let painter = ui.painter();
    let mut runs: Vec<Run> = Vec::new();
    let mut marks: Vec<MarkPos> = Vec::new();
    let mut chips: Vec<PlacedChip> = Vec::new();
    for (li, line) in lines.iter().enumerate() {
        let y_center = origin.y + li as f32 * LINE_H + LINE_H * 0.5;
        let mut x = origin.x;
        let mut k = line.start;
        while k < line.end {
            match &items[k].kind {
                ItemKind::Char { .. } => {
                    let seg = items[k].seg;
                    let mut text = String::new();
                    let mut bounds: Vec<(usize, f32)> = Vec::new();
                    let mut dx = 0.0f32;
                    if let ItemKind::Char { byte, .. } = &items[k].kind {
                        bounds.push((*byte, 0.0));
                    }
                    while k < line.end {
                        match &items[k].kind {
                            ItemKind::Char { byte, ch, w } if items[k].seg == seg => {
                                text.push(*ch);
                                dx += *w;
                                bounds.push((byte + ch.len_utf8(), dx));
                                k += 1;
                            }
                            _ => break,
                        }
                    }
                    let galley = painter.layout_no_wrap(text, text_font.clone(), TEXT);
                    let gy = y_center - galley.size().y * 0.5;
                    runs.push(Run {
                        seg,
                        line: li,
                        x,
                        bounds,
                        galley,
                        pos: egui::pos2(x, gy),
                    });
                    x += dx;
                }
                ItemKind::Chip { label, w } => {
                    let rect = Rect::from_min_size(
                        egui::pos2(x, y_center - CHIP_H * 0.5),
                        egui::vec2(*w, CHIP_H),
                    );
                    chips.push(PlacedChip {
                        seg: items[k].seg,
                        rect,
                        label: label.clone(),
                    });
                    x += *w;
                    k += 1;
                }
                ItemKind::Mark => {
                    marks.push(MarkPos {
                        seg: items[k].seg,
                        line: li,
                        x,
                    });
                    k += 1;
                }
                ItemKind::Newline { .. } => {
                    k += 1;
                }
            }
        }
    }

    Layout {
        items,
        lines,
        runs,
        marks,
        chips,
        origin,
    }
}

// ---------------------------------------------------------------------------
// Painting helpers
// ---------------------------------------------------------------------------

fn chip_icon_and_accent(seg: &Segment) -> (Icon, Color32) {
    match seg {
        Segment::Attachment { mime, .. } => {
            if mime.starts_with("image/") {
                (Icon::Image, BLUE)
            } else {
                (Icon::File, GOLD)
            }
        }
        Segment::Quote { .. } => (Icon::Quote, GREEN_LIGHT),
        Segment::Text { .. } => (Icon::File, MUTED),
    }
}

fn paint_chip(
    painter: &egui::Painter,
    rect: Rect,
    label: &str,
    seg: &Segment,
    hovered: bool,
    chip_font: &egui::FontId,
    alpha: u8,
) {
    let with_alpha = |c: Color32| Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), alpha);
    let bg = if hovered {
        NORI_RAISED_HOVER
    } else {
        NORI_RAISED
    };
    painter.rect_filled(rect, egui::CornerRadius::same(CHIP_RADIUS), with_alpha(bg));
    painter.rect_stroke(
        rect,
        egui::CornerRadius::same(CHIP_RADIUS),
        egui::Stroke::new(1.0, with_alpha(NORI_BORDER)),
        egui::StrokeKind::Inside,
    );
    let icon_rect = Rect::from_min_size(
        egui::pos2(rect.left() + CHIP_PAD_X, rect.center().y - CHIP_ICON * 0.5),
        egui::vec2(CHIP_ICON, CHIP_ICON),
    );
    if hovered {
        // WorkBuddy swaps the icon for a remove cross on hover.
        let c = icon_rect.center();
        let r = 4.0;
        let stroke = egui::Stroke::new(1.5, with_alpha(TEXT));
        painter.add(egui::Shape::line(
            vec![
                egui::pos2(c.x - r, c.y - r),
                egui::pos2(c.x + r, c.y + r),
            ],
            stroke,
        ));
        painter.add(egui::Shape::line(
            vec![
                egui::pos2(c.x - r, c.y + r),
                egui::pos2(c.x + r, c.y - r),
            ],
            stroke,
        ));
    } else {
        let (icon, accent) = chip_icon_and_accent(seg);
        draw_icon(painter, icon_rect, icon, with_alpha(accent));
    }
    painter.text(
        egui::pos2(icon_rect.right() + CHIP_GAP, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        chip_font.clone(),
        with_alpha(TEXT),
    );
}

// ---------------------------------------------------------------------------
// Widget
// ---------------------------------------------------------------------------

fn handle_keys(
    ui: &Ui,
    segments: &mut Vec<Segment>,
    state: &mut EditorState,
    layout: &Layout,
) -> bool {
    let mut submitted = false;
    let events = ui.input(|i| i.events.clone());
    for ev in events {
        match ev {
            egui::Event::Text(t) => {
                let t: String = t.chars().filter(|c| *c != '\n' && *c != '\r').collect();
                if !t.is_empty() {
                    state.caret = insert_text(segments, state.caret, &t);
                }
            }
            egui::Event::Paste(t) => {
                let t = t.replace("\r\n", "\n").replace('\r', "\n");
                state.caret = insert_text(segments, state.caret, &t);
            }
            egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => {
                let ctrl = modifiers.ctrl || modifiers.command;
                match key {
                    egui::Key::Enter => {
                        if ctrl {
                            submitted = true;
                        } else {
                            state.caret = insert_text(segments, state.caret, "\n");
                        }
                    }
                    egui::Key::Backspace => {
                        let caret = clamp_caret(segments, state.caret);
                        if caret.offset > 0 {
                            if let Some(Segment::Text { text }) = segments.get_mut(caret.seg) {
                                let prev = prev_char_boundary(text, caret.offset);
                                text.replace_range(prev..caret.offset, "");
                                state.caret = Caret {
                                    seg: caret.seg,
                                    offset: prev,
                                };
                            }
                        } else if caret.seg >= 2 {
                            state.caret = remove_chip(segments, caret.seg - 1);
                        }
                    }
                    egui::Key::Delete => {
                        let caret = clamp_caret(segments, state.caret);
                        let len = text_len(segments, caret.seg);
                        if caret.offset < len {
                            if let Some(Segment::Text { text }) = segments.get_mut(caret.seg) {
                                let next = next_char_boundary(text, caret.offset);
                                text.replace_range(caret.offset..next, "");
                            }
                        } else if caret.seg + 2 < segments.len() {
                            state.caret = remove_chip(segments, caret.seg + 1);
                        }
                    }
                    egui::Key::ArrowLeft => {
                        let caret = clamp_caret(segments, state.caret);
                        if caret.offset > 0 {
                            let text = match &segments[caret.seg] {
                                Segment::Text { text } => text.as_str(),
                                _ => "",
                            };
                            state.caret = Caret {
                                seg: caret.seg,
                                offset: prev_char_boundary(text, caret.offset),
                            };
                        } else if caret.seg >= 2 {
                            state.caret = Caret {
                                seg: caret.seg - 2,
                                offset: text_len(segments, caret.seg - 2),
                            };
                        }
                    }
                    egui::Key::ArrowRight => {
                        let caret = clamp_caret(segments, state.caret);
                        let len = text_len(segments, caret.seg);
                        if caret.offset < len {
                            let text = match &segments[caret.seg] {
                                Segment::Text { text } => text.as_str(),
                                _ => "",
                            };
                            state.caret = Caret {
                                seg: caret.seg,
                                offset: next_char_boundary(text, caret.offset),
                            };
                        } else if caret.seg + 2 < segments.len() {
                            state.caret = Caret {
                                seg: caret.seg + 2,
                                offset: 0,
                            };
                        }
                    }
                    egui::Key::ArrowUp | egui::Key::ArrowDown => {
                        let caret = clamp_caret(segments, state.caret);
                        let (line, x) = layout.caret_pos(caret);
                        let target = if key == egui::Key::ArrowUp {
                            line.saturating_sub(1)
                        } else {
                            (line + 1).min(layout.lines.len().saturating_sub(1))
                        };
                        if target != line {
                            let y = layout.line_top(target) + LINE_H * 0.5;
                            state.caret = layout.caret_at(segments, egui::pos2(x, y));
                        }
                    }
                    egui::Key::Home => {
                        let caret = clamp_caret(segments, state.caret);
                        if ctrl {
                            state.caret = Caret::start();
                        } else {
                            let (line, _) = layout.caret_pos(caret);
                            state.caret = layout
                                .lines
                                .get(line)
                                .map(|l| l.anchor)
                                .unwrap_or(caret);
                        }
                    }
                    egui::Key::End => {
                        let caret = clamp_caret(segments, state.caret);
                        if ctrl {
                            state.caret = end_caret(segments);
                        } else {
                            let (line, _) = layout.caret_pos(caret);
                            state.caret = layout
                                .lines
                                .get(line)
                                .map(|l| l.end_caret)
                                .unwrap_or(caret);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    submitted
}

/// The inline rich composer.  Draws `segments` inside the current layout
/// cursor and handles text editing, chip hover-remove and chip drag-reorder.
pub fn rich_input(
    ui: &mut Ui,
    id_salt: &str,
    segments: &mut Vec<Segment>,
    state: &mut EditorState,
    placeholder: &str,
) -> RichInputResponse {
    let mut submitted = false;
    canonicalize(segments);
    state.caret = clamp_caret(segments, state.caret);
    if state.drag.as_ref().is_some_and(|d| d.chip >= segments.len() || segments[d.chip].is_text()) {
        state.drag = None;
    }

    let text_font = font_regular(13.0);
    let chip_font = font_bold(12.3);
    let avail_w = ui.available_width().max(120.0);
    let inner_w = (avail_w - 2.0 * PAD_X).max(60.0);
    let _ = id_salt;

    // Probe layout pass (needs the origin; origin is the rect min, which is
    // known after allocation — allocate using a first-pass height estimate).
    let probe_origin = ui.cursor().min + egui::vec2(PAD_X, PAD_Y);
    let probe = build_layout(ui, segments, probe_origin, inner_w, &text_font, &chip_font);
    let height = PAD_Y * 2.0 + probe.lines.len().max(1) as f32 * LINE_H;
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(avail_w, height),
        egui::Sense::click_and_drag(),
    );
    let origin = rect.min + egui::vec2(PAD_X, PAD_Y);
    let layout = if (origin - probe_origin).length_sq() < 0.01 {
        probe
    } else {
        build_layout(ui, segments, origin, inner_w, &text_font, &chip_font)
    };
    let painter = ui.painter().clone();

    // Text runs (painted after the final layout is known).
    for run in &layout.runs {
        painter.galley(run.pos, run.galley.clone(), TEXT);
    }

    // Placeholder when the document is empty.
    let is_empty = segments.len() == 1
        && matches!(&segments[0], Segment::Text { text } if text.is_empty());
    if is_empty && !placeholder.is_empty() {
        painter.text(
            egui::pos2(origin.x, origin.y + LINE_H * 0.5),
            egui::Align2::LEFT_CENTER,
            placeholder,
            text_font.clone(),
            NORI_TEXT_MUTED,
        );
    }

    // Hover state (chips) — only when not dragging.
    let pointer = ui.input(|i| i.pointer.hover_pos());
    let interact_pos = ui.input(|i| i.pointer.interact_pos());
    let primary_pressed = ui.input(|i| i.pointer.primary_pressed());
    let primary_down = ui.input(|i| i.pointer.primary_down());
    let press_origin = ui.input(|i| i.pointer.press_origin());

    if state.drag.is_none() {
        state.hover_chip = pointer
            .filter(|p| rect.contains(*p))
            .and_then(|p| layout.chip_at(p))
            .map(|c| c.seg);
    } else {
        state.hover_chip = None;
    }

    // --- start a chip drag
    if state.drag.is_none() && resp.drag_started() {
        if let Some(origin_pos) = press_origin {
            if let Some(pc) = layout.chip_at(origin_pos) {
                state.drag = Some(DragState {
                    chip: pc.seg,
                    grab: egui::vec2(origin_pos.x - pc.rect.min.x, origin_pos.y - pc.rect.min.y),
                    pointer: origin_pos,
                    drop: state.caret,
                    drop_line: 0,
                    drop_x: pc.rect.left(),
                });
            }
        }
    }

    // --- chip drag in progress
    if let Some(mut drag) = state.drag.take() {
        let ptr = interact_pos.or(pointer).unwrap_or(drag.pointer);
        drag.pointer = ptr;
        let drop = layout.caret_at(segments, ptr);
        drag.drop = drop;
        let (dl, dx) = layout.caret_pos(drop);
        drag.drop_line = dl;
        drag.drop_x = dx;
        let original = layout.chips.iter().find(|c| c.seg == drag.chip);
        // placeholder where the chip was
        if let Some(pc) = original {
            painter.rect_filled(
                pc.rect,
                egui::CornerRadius::same(CHIP_RADIUS),
                tint_bg(NORI_ACCENT),
            );
            painter.rect_stroke(
                pc.rect,
                egui::CornerRadius::same(CHIP_RADIUS),
                egui::Stroke::new(1.0, NORI_ACCENT),
                egui::StrokeKind::Inside,
            );
        }
        // drop indicator
        let top = layout.line_top(dl);
        painter.line_segment(
            [
                egui::pos2(dx, top + 4.0),
                egui::pos2(dx, top + LINE_H - 4.0),
            ],
            egui::Stroke::new(2.0, NORI_ACCENT_BRIGHT),
        );
        // ghost chip under the pointer
        if let Some(pc) = original {
            let ghost = Rect::from_min_size(
                ptr - drag.grab,
                egui::vec2(pc.rect.width(), CHIP_H),
            );
            paint_chip(
                &painter,
                ghost,
                &pc.label,
                &segments[drag.chip],
                false,
                &chip_font,
                DRAG_ALPHA,
            );
        }
        if resp.drag_stopped() || !primary_down {
            state.caret = move_chip(segments, drag.chip, drop);
            state.drag = None;
            state.hover_chip = None;
        } else {
            state.drag = Some(drag);
        }
    } else {
        // --- paint chips (non-dragged state)
        for pc in &layout.chips {
            paint_chip(
                &painter,
                pc.rect,
                &pc.label,
                &segments[pc.seg],
                state.hover_chip == Some(pc.seg),
                &chip_font,
                255,
            );
        }

        // --- caret placement on press (text area) and remove on chip cross
        if primary_pressed {
            if let Some(pos) = pointer.or(interact_pos) {
                if rect.contains(pos) {
                    if layout.chip_at(pos).is_none() {
                        state.caret = layout.caret_at(segments, pos);
                        resp.request_focus();
                    }
                } else if resp.has_focus() {
                    resp.surrender_focus();
                }
            }
        }
        if resp.clicked() {
            if let Some(pos) = interact_pos.or(pointer) {
                if let Some(pc) = layout.chip_at(pos) {
                    // The left icon zone is the remove cross on hover.
                    let zone_right = pc.rect.left() + CHIP_PAD_X + CHIP_ICON + 2.0;
                    if pos.x <= zone_right {
                        state.caret = remove_chip(segments, pc.seg);
                        state.hover_chip = None;
                    }
                } else if rect.contains(pos) {
                    state.caret = layout.caret_at(segments, pos);
                    resp.request_focus();
                }
            }
        }
    }

    // --- keyboard
    let focused = resp.has_focus();
    if focused && state.drag.is_none() {
        let ksubmitted = handle_keys(ui, segments, state, &layout);
        submitted |= ksubmitted;
    }

    // --- caret
    if focused && state.drag.is_none() {
        let blink_on = (ui.input(|i| i.time) * 1.4).fract() < 0.62;
        if blink_on {
            let (line, x) = layout.caret_pos(state.caret);
            let top = layout.line_top(line);
            painter.line_segment(
                [
                    egui::pos2(x, top + 5.0),
                    egui::pos2(x, top + LINE_H - 5.0),
                ],
                egui::Stroke::new(1.6, TEXT),
            );
        }
    }

    RichInputResponse { submitted }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chip(name: &str) -> Segment {
        Segment::Attachment {
            name: name.into(),
            mime: "text/plain".into(),
            size: 1,
            path: format!("C:/q/{name}"),
        }
    }

    #[test]
    fn canonicalize_alternates_text_and_chips() {
        let mut segs = vec![chip("a"), Segment::text("x"), chip("b")];
        canonicalize(&mut segs);
        assert_eq!(segs.len(), 5);
        assert!(segs[0].is_text() && !segs[1].is_text() && segs[2].is_text());
        assert!(!segs[3].is_text() && segs[4].is_text());
        assert_eq!(document_text(&segs), "x");
        // adjacent text segments merge
        let mut segs = vec![Segment::text("a"), Segment::text("b")];
        canonicalize(&mut segs);
        assert_eq!(segs.len(), 1);
        assert_eq!(document_text(&segs), "ab");
    }

    #[test]
    fn insert_chip_splits_text_and_places_caret_after() {
        let mut segs = vec![Segment::text("hello world")];
        let caret = insert_chip(&mut segs, Caret { seg: 0, offset: 5 }, chip("f.txt"));
        assert_eq!(caret, Caret { seg: 2, offset: 0 });
        assert_eq!(segs.len(), 3);
        assert!(matches!(&segs[0], Segment::Text { text } if text == "hello"));
        assert!(!segs[1].is_text());
        assert!(matches!(&segs[2], Segment::Text { text } if text == " world"));
        // typing after the chip continues the text after it
        let caret = insert_text(&mut segs, caret, "!");
        assert_eq!(caret, Caret { seg: 2, offset: 1 });
        assert_eq!(document_text(&segs), "hello! world");
        // a second chip right after the first gets its own text segment
        let caret2 = insert_chip(&mut segs, caret, chip("g.txt"));
        assert_eq!(segs.len(), 5);
        assert_eq!(caret2, Caret { seg: 4, offset: 0 });
        assert!(matches!(&segs[2], Segment::Text { text } if text == "!"));
    }

    #[test]
    fn remove_chip_merges_text_and_returns_caret_at_its_place() {
        let mut segs = vec![Segment::text("ab")];
        let c = insert_chip(&mut segs, Caret { seg: 0, offset: 1 }, chip("f.txt"));
        let _ = insert_text(&mut segs, c, "XY");
        // "a[f]XYb"
        assert_eq!(document_text(&segs), "aXYb");
        let caret = remove_chip(&mut segs, 1);
        assert_eq!(segs.len(), 1);
        assert_eq!(document_text(&segs), "aXYb");
        assert_eq!(caret, Caret { seg: 0, offset: 1 });
    }

    #[test]
    fn move_chip_reorders_across_text_and_chips() {
        // "one [A] two [B] three"
        let mut segs = vec![Segment::text("one two three")];
        let c = insert_chip(&mut segs, Caret { seg: 0, offset: 4 }, chip("A"));
        let _ = insert_text(&mut segs, c, "");
        // segs: Text("one "), A, Text("two three")
        let c2 = insert_chip(&mut segs, Caret { seg: 2, offset: 4 }, chip("B"));
        let _ = c2;
        // segs: Text("one "), A, Text("two "), B, Text("three")
        assert_eq!(segs.len(), 5);
        // move B before A: drop at end of first text segment (offset 4)
        let caret = move_chip(&mut segs, 3, Caret { seg: 0, offset: 4 });
        assert_eq!(segs.len(), 5);
        let names: Vec<String> = segs.iter().filter(|s| !s.is_text()).map(|s| s.chip_label()).collect();
        assert_eq!(names, vec!["B".to_string(), "A".to_string()]);
        assert_eq!(document_text(&segs), "one two three");
        assert_eq!(caret, Caret { seg: 2, offset: 0 });
        // move B (now at 1) back after A: segs are Text("one "), B, Text("two "), A, Text("three")
        let caret = move_chip(&mut segs, 1, Caret { seg: 4, offset: 0 });
        let names: Vec<String> = segs.iter().filter(|s| !s.is_text()).map(|s| s.chip_label()).collect();
        assert_eq!(names, vec!["A".to_string(), "B".to_string()]);
        assert_eq!(document_text(&segs), "one two three");
        assert_eq!(caret, Caret { seg: 4, offset: 0 });
        // dropping at the end of "one two " puts B before A again
        let caret = move_chip(&mut segs, 3, Caret { seg: 0, offset: 8 });
        let names: Vec<String> = segs.iter().filter(|s| !s.is_text()).map(|s| s.chip_label()).collect();
        assert_eq!(names, vec!["B".to_string(), "A".to_string()]);
        assert_eq!(document_text(&segs), "one two three");
        assert_eq!(caret, Caret { seg: 2, offset: 0 });
        // dropping a chip at its own position is a no-op
        let before = format!("{:?}", segs.iter().map(|s| s.chip_label()).collect::<Vec<_>>());
        let _ = move_chip(&mut segs, 1, Caret { seg: 0, offset: 4 });
        let after = format!("{:?}", segs.iter().map(|s| s.chip_label()).collect::<Vec<_>>());
        assert_eq!(before, after);
    }

    #[test]
    fn insert_text_filters_controls_and_clamps_caret() {
        let mut segs = vec![Segment::text("abc")];
        let caret = insert_text(&mut segs, Caret { seg: 0, offset: 99 }, "d\u{0007}e");
        assert_eq!(caret, Caret { seg: 0, offset: 5 });
        assert_eq!(document_text(&segs), "abcde");
        let clamped = clamp_caret(&segs, Caret { seg: 7, offset: 3 });
        assert_eq!(clamped, Caret { seg: 0, offset: 5 });
    }
}
