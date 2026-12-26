//! Auto Account Router & Credits tab: settings, live quota decision status and
//! the merged Accounts & Credits table (free quota + paid credits + check-in).

use super::*;
use chrono::TimeZone;

fn drag_u64(ui: &mut Ui, value: &mut u64, range: std::ops::RangeInclusive<u64>) {
    ui.add(egui::DragValue::new(value).range(range).speed(1.0));
}

fn drag_i64(ui: &mut Ui, value: &mut i64, range: std::ops::RangeInclusive<i64>) {
    ui.add(egui::DragValue::new(value).range(range).speed(1.0));
}

fn drag_f64(ui: &mut Ui, value: &mut f64, range: std::ops::RangeInclusive<f64>) {
    ui.add(
        egui::DragValue::new(value)
            .range(range)
            .speed(0.5)
            .max_decimals(2),
    );
}

// ---------------------------------------------------------------------------
// Merged Accounts & Credits table (grouped two-tier header)
// ---------------------------------------------------------------------------

const TBL_GROUP_H: f32 = 28.0;
const TBL_HEAD_H: f32 = 32.0;
const TBL_ROW_H: f32 = 38.0;
const TBL_CELL_PAD: f32 = 10.0;

/// Fixed column widths for the 13 merged columns.
const TBL_COLS: [f32; 13] = [
    210.0, // Account
    80.0,  // Active
    90.0,  // State
    84.0,  // Remaining
    144.0, // Resets
    104.0, // Evidence
    90.0,  // Balance
    96.0,  // Plan
    110.0, // Checked in today
    136.0, // Check-in state
    58.0,  // Streak
    84.0,  // Daily credit
    140.0, // Detail
];

const TBL_HEADERS: [&str; 13] = [
    "Account",
    "Active",
    "State",
    "Remaining",
    "Resets",
    "Evidence",
    "Balance",
    "Plan",
    "Checked in today",
    "Check-in state",
    "Streak",
    "Daily credit",
    "Detail",
];

/// (first column, column count, label) for the two-tier header's top row.
const TBL_GROUPS: [(usize, usize, &str); 5] = [
    (0, 2, "Identity"),
    (2, 4, "Free quota"),
    (6, 2, "Paid credits"),
    (8, 4, "Daily check-in"),
    (12, 1, ""),
];

/// One row of the merged table: an account plus its free-quota snapshot and
/// its paid-credit / check-in record (either side may be missing).
struct MergedAccountRow {
    uid: String,
    email: String,
    is_current: bool,
    quota: Option<quota::ModelQuota>,
    credit: Option<AccountCredit>,
}

fn tbl_total_width() -> f32 {
    TBL_COLS.iter().sum()
}

fn tbl_col_left(index: usize) -> f32 {
    TBL_COLS[..index].iter().sum()
}

/// Run a closure inside a fixed cell rect with horizontal padding and clipping.
fn tbl_cell<R>(
    ui: &mut Ui,
    rect: egui::Rect,
    salt: (usize, usize),
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let inner = rect.shrink2(egui::Vec2::new(TBL_CELL_PAD, 0.0));
    let clip = ui.clip_rect().intersect(inner);
    ui.scope_builder(
        egui::UiBuilder::new()
            .id_salt(("wb_tbl_cell", salt.0, salt.1))
            .max_rect(inner)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            ui.set_clip_rect(clip);
            add(ui)
        },
    )
    .inner
}

fn tbl_dash(ui: &mut Ui) {
    ui.label(RichText::new("-").font(font_regular(12.0)).color(MUTED));
}

/// 22px rounded avatar tile showing the first letter of the account email.
fn account_avatar(ui: &mut Ui, name: &str, accent: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(22.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let radius = egui::CornerRadius::same(RADIUS_SM);
        painter.rect_filled(rect, radius, tint_bg(accent));
        painter.rect_stroke(
            rect,
            radius,
            egui::Stroke::new(1.0, tint_border(accent)),
            egui::StrokeKind::Inside,
        );
        let initial = name
            .chars()
            .find(|c| c.is_alphanumeric())
            .unwrap_or('?')
            .to_uppercase()
            .next()
            .unwrap_or('?');
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            initial.to_string(),
            font_bold(10.0),
            tone_fg(accent),
        );
    }
    ui.add_space(8.0);
}

/// Free-quota state label and colour for the tracked model.
fn quota_state_info(s: &quota::ModelQuota) -> (String, Color32) {
    if s.is_capped || s.status == "exhausted" {
        ("Exhausted".to_string(), DANGER)
    } else if s.remaining.is_some() || s.status_str.trim().is_empty() {
        ("Available".to_string(), GREEN_LIGHT)
    } else {
        (s.status_str.clone(), GREEN_LIGHT)
    }
}

/// Total credits with thousands separators and up to two decimals.
fn format_total_credits(value: f64) -> String {
    let cents_total = if value.is_finite() {
        (value.max(0.0) * 100.0).round() as i64
    } else {
        0
    };
    let whole = cents_total / 100;
    let cents = cents_total % 100;
    let digits = whole.to_string();
    let mut grouped = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    if cents > 0 {
        format!("{grouped}.{cents:02}")
    } else {
        grouped
    }
}

/// Compact Nori stat tile used by the credits summary strip.
fn credit_stat(
    ui: &mut Ui,
    width: f32,
    label: &str,
    value: &str,
    value_color: Color32,
    sub: &str,
) {
    const HEIGHT: f32 = 74.0;
    let (rect, _) = ui.allocate_exact_size(egui::Vec2::new(width, HEIGHT), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter().with_clip_rect(rect);
    let radius = egui::CornerRadius::same(RADIUS_LG);
    painter.rect_filled(rect, radius, CARD);
    painter.rect_stroke(
        rect,
        radius,
        egui::Stroke::new(1.0, BORDER),
        egui::StrokeKind::Inside,
    );
    let left = rect.left() + 14.0;
    painter.text(
        egui::Pos2::new(left, rect.top() + 10.0),
        egui::Align2::LEFT_TOP,
        label,
        font_bold(11.0),
        MUTED,
    );
    painter.text(
        egui::Pos2::new(left, rect.top() + 27.0),
        egui::Align2::LEFT_TOP,
        value,
        font_bold(20.0),
        value_color,
    );
    painter.text(
        egui::Pos2::new(left, rect.top() + 53.0),
        egui::Align2::LEFT_TOP,
        sub,
        font_regular(10.8),
        MUTED,
    );
}

/// Paint the table chrome (rounded container, two-tier header, row
/// backgrounds and hairlines) and then lay the cell widgets on top.
fn draw_merged_table(ui: &mut Ui, rows: &[MergedAccountRow], total_w: f32) {
    let body_h = rows.len() as f32 * TBL_ROW_H;
    let table_h = TBL_GROUP_H + TBL_HEAD_H + body_h;
    let (table_rect, _) =
        ui.allocate_exact_size(egui::Vec2::new(total_w, table_h), egui::Sense::hover());
    let painter = ui.painter().clone();
    let radius = egui::CornerRadius::same(RADIUS_LG);

    // Container surface + hairline border.
    painter.rect_filled(table_rect, radius, CARD);
    painter.rect_stroke(
        table_rect,
        radius,
        egui::Stroke::new(1.0, BORDER),
        egui::StrokeKind::Inside,
    );

    // Top tier: column groups, centered across their spans.
    let group_rect =
        egui::Rect::from_min_size(table_rect.min, egui::Vec2::new(total_w, TBL_GROUP_H));
    painter.rect_filled(
        group_rect,
        egui::CornerRadius {
            nw: RADIUS_LG,
            ne: RADIUS_LG,
            sw: 0,
            se: 0,
        },
        CARD,
    );
    for (first, count, label) in TBL_GROUPS {
        if label.is_empty() {
            continue;
        }
        let x0 = group_rect.left() + tbl_col_left(first);
        let w: f32 = TBL_COLS[first..first + count].iter().sum();
        painter.text(
            egui::Pos2::new(x0 + w / 2.0, group_rect.center().y),
            egui::Align2::CENTER_CENTER,
            label,
            font_bold(11.0),
            NORI_TEXT_STRONG,
        );
    }
    painter.hline(
        group_rect.x_range(),
        group_rect.bottom(),
        egui::Stroke::new(1.0, BORDER),
    );

    // Second tier: column labels.
    let head_rect = egui::Rect::from_min_size(
        egui::Pos2::new(table_rect.left(), group_rect.bottom()),
        egui::Vec2::new(total_w, TBL_HEAD_H),
    );
    painter.rect_filled(head_rect, egui::CornerRadius::ZERO, PANEL);
    for (i, label) in TBL_HEADERS.iter().enumerate() {
        painter.text(
            egui::Pos2::new(
                head_rect.left() + tbl_col_left(i) + TBL_CELL_PAD,
                head_rect.center().y,
            ),
            egui::Align2::LEFT_CENTER,
            *label,
            font_bold(11.0),
            MUTED,
        );
    }
    painter.hline(
        head_rect.x_range(),
        head_rect.bottom(),
        egui::Stroke::new(1.0, BORDER),
    );

    // Row backgrounds: accent tint for the active account, soft hover wash,
    // and a hairline separator between rows.
    let rows_top = head_rect.bottom();
    let hover_bg = mix(CARD, Color32::WHITE, 0.03);
    let current_bg = mix(CARD, GREEN, 0.08);
    for (idx, row) in rows.iter().enumerate() {
        let top = rows_top + idx as f32 * TBL_ROW_H;
        let rect = egui::Rect::from_min_size(
            egui::Pos2::new(table_rect.left(), top),
            egui::Vec2::new(total_w, TBL_ROW_H),
        );
        let last = idx + 1 == rows.len();
        let hovered = ui.rect_contains_pointer(rect);
        let bg = if row.is_current {
            current_bg
        } else if hovered {
            hover_bg
        } else {
            CARD
        };
        let row_radius = if last {
            egui::CornerRadius {
                nw: 0,
                ne: 0,
                sw: RADIUS_LG,
                se: RADIUS_LG,
            }
        } else {
            egui::CornerRadius::ZERO
        };
        painter.rect_filled(rect, row_radius, bg);
        if !last {
            painter.hline(
                rect.x_range(),
                rect.bottom(),
                egui::Stroke::new(1.0, NORI_BORDER_SUBTLE),
            );
        }
    }

    // Cell widgets (pills, labels, tooltips) drawn on top of the chrome.
    for (idx, row) in rows.iter().enumerate() {
        let top = rows_top + idx as f32 * TBL_ROW_H;
        let left = table_rect.left();
        let cell_rect = |i: usize| {
            egui::Rect::from_min_size(
                egui::Pos2::new(left + tbl_col_left(i), top),
                egui::Vec2::new(TBL_COLS[i], TBL_ROW_H),
            )
        };

        // 0 — Account (avatar + email)
        tbl_cell(ui, cell_rect(0), (idx, 0), |ui| {
            let accent = if row.is_current { GREEN_LIGHT } else { MUTED };
            account_avatar(ui, &row.email, accent);
            ui.add(
                egui::Label::new(
                    RichText::new(&row.email)
                        .font(if row.is_current {
                            font_xbold(12.0)
                        } else {
                            font_bold(12.0)
                        })
                        .color(if row.is_current {
                            NORI_TEXT_STRONG
                        } else {
                            TEXT
                        }),
                )
                .truncate(),
            )
            .on_hover_text(format!("{}\nAccount ID: {}", row.email, row.uid));
        });

        // 1 — Active
        tbl_cell(ui, cell_rect(1), (idx, 1), |ui| {
            if row.is_current {
                let _ = pill_solid(ui, "Current", GREEN);
            } else {
                tbl_dash(ui);
            }
        });

        // 2 — Free-quota state
        tbl_cell(ui, cell_rect(2), (idx, 2), |ui| match &row.quota {
            Some(s) => {
                let (text, color) = quota_state_info(s);
                let _ = pill(ui, &text, color);
            }
            None => {
                let _ = pill(ui, "No data", MUTED);
            }
        });

        // 3 — Remaining
        tbl_cell(ui, cell_rect(3), (idx, 3), |ui| {
            match row.quota.as_ref().and_then(|s| s.remaining) {
                Some(n) => {
                    ui.label(
                        RichText::new(format!("{n} left"))
                            .font(font_bold(12.0))
                            .color(TEXT),
                    );
                }
                None => tbl_dash(ui),
            }
        });

        // 4 — Resets
        tbl_cell(ui, cell_rect(4), (idx, 4), |ui| {
            let text = row
                .quota
                .as_ref()
                .and_then(|s| s.reset_friendly.clone().or_else(|| s.reset_dt_str.clone()));
            match text {
                Some(t) => {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&t).font(font_regular(11.3)).color(TEXT_SOFT),
                        )
                        .truncate(),
                    )
                    .on_hover_text(t);
                }
                None => tbl_dash(ui),
            }
        });

        // 5 — Evidence
        tbl_cell(ui, cell_rect(5), (idx, 5), |ui| {
            let ev = row
                .quota
                .as_ref()
                .map(|s| s.evidence.trim().to_string())
                .unwrap_or_default();
            if ev.is_empty() || ev == "none" {
                tbl_dash(ui);
            } else {
                let _ = pill(ui, &truncate(&ev, 12), GOLD).on_hover_text(ev.clone());
            }
        });

        // 6 — Balance
        tbl_cell(ui, cell_rect(6), (idx, 6), |ui| match &row.credit {
            Some(c) if c.balance_ok && !c.balance.trim().is_empty() => {
                let text = c.balance.trim();
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("{text} cr"))
                            .font(font_xbold(12.0))
                            .color(GOLD),
                    )
                    .truncate(),
                )
                .on_hover_text(format!("{text} credits"));
            }
            Some(c) => {
                let tip = if c.balance_error.is_empty() {
                    "Balance could not be read.".to_string()
                } else {
                    c.balance_error.clone()
                };
                let _ = ui
                    .add(
                        egui::Label::new(
                            RichText::new("unavailable")
                                .font(font_bold(11.5))
                                .color(DANGER),
                        )
                        .truncate(),
                    )
                    .on_hover_text(tip);
            }
            None => tbl_dash(ui),
        });

        // 7 — Plan
        tbl_cell(ui, cell_rect(7), (idx, 7), |ui| match &row.credit {
            Some(c) => {
                let plan = match c.is_paid {
                    Some(true) => "Paid",
                    Some(false) => "Free",
                    None => "-",
                };
                let text = if c.subscription.is_empty() {
                    plan.to_string()
                } else {
                    format!("{plan} ({})", c.subscription)
                };
                let _ = pill(
                    ui,
                    &truncate(&text, 13),
                    if c.is_paid == Some(true) {
                        GREEN_LIGHT
                    } else {
                        MUTED
                    },
                )
                .on_hover_text(text);
            }
            None => tbl_dash(ui),
        });

        // 8 — Checked in today
        tbl_cell(ui, cell_rect(8), (idx, 8), |ui| {
            match row.credit.as_ref().and_then(|c| c.checked_in_today) {
                Some(true) => {
                    let _ = pill_solid(ui, "Yes", GREEN);
                }
                Some(false) => {
                    let _ = pill(ui, "No", GOLD);
                }
                None => tbl_dash(ui),
            }
        });

        // 9 — Check-in state
        tbl_cell(ui, cell_rect(9), (idx, 9), |ui| match &row.credit {
            Some(c) => {
                let (label, color) = checkin_state_info(c);
                if label == "-" {
                    tbl_dash(ui);
                } else {
                    let _ = pill(ui, &label, color);
                }
            }
            None => tbl_dash(ui),
        });

        // 10 — Streak
        tbl_cell(ui, cell_rect(10), (idx, 10), |ui| {
            match row.credit.as_ref().and_then(|c| c.streak_days) {
                Some(d) => {
                    ui.label(
                        RichText::new(format!("{d} d"))
                            .font(font_bold(12.0))
                            .color(GOLD),
                    );
                }
                None => tbl_dash(ui),
            }
        });

        // 11 — Daily credit
        tbl_cell(ui, cell_rect(11), (idx, 11), |ui| {
            match row
                .credit
                .as_ref()
                .and_then(|c| c.daily_credit.as_ref())
                .filter(|v| !v.is_empty())
            {
                Some(v) => {
                    ui.label(
                        RichText::new(format!("{v} cr"))
                            .font(font_bold(12.0))
                            .color(TEXT),
                    );
                }
                None => tbl_dash(ui),
            }
        });

        // 12 — Detail
        tbl_cell(ui, cell_rect(12), (idx, 12), |ui| match &row.credit {
            Some(c) => {
                let detail = if !c.balance_error.is_empty() {
                    c.balance_error.clone()
                } else if !c.checkin_message.is_empty() {
                    c.checkin_message.clone()
                } else if !c.checkin_state.is_empty() && c.checkin_state != "not_run" {
                    c.checkin_state.clone()
                } else {
                    String::new()
                };
                if detail.is_empty() || detail == "-" {
                    tbl_dash(ui);
                } else {
                    let danger = !c.balance_error.is_empty();
                    ui.add(
                        egui::Label::new(
                            RichText::new(&detail)
                                .font(font_regular(10.8))
                                .color(if danger { NORI_DANGER_TEXT } else { MUTED }),
                        )
                        .truncate(),
                    )
                    .on_hover_text(detail);
                }
            }
            None => tbl_dash(ui),
        });
    }
}

impl QuestApp {
    pub(super) fn router_tab(&mut self, ui: &mut Ui) {
        // Dropdown / field changes apply immediately: push them to the running
        // monitor thread and refresh the status card with the new model/mode.
        if self.sync_shared_router_config() {
            self.refresh_router_status();
        }
        tab_header(
            ui,
            Icon::Router,
            BLUE,
            "Auto Account Router & Credits",
            "Watch the selected free model's quota, hand the interrupted conversation to another saved account, and track daily credits.",
            |ui| {
                let _ = pill(
                    ui,
                    if self.monitor_running {
                        "Monitor on"
                    } else {
                        "Monitor off"
                    },
                    if self.monitor_running { GREEN } else { MUTED },
                );
                if self.router_cfg.dry_run {
                    let _ = pill(ui, "Dry run", GOLD);
                }
            },
        );

        // ---------------------------------------------------------- error banner
        if let Some(err) = self.router_error.clone() {
            callout_frame(DANGER).show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let _ = pill_icon(ui, Icon::Warning, "Router error", DANGER);
                    ui.add(
                        egui::Label::new(
                            RichText::new(&err)
                                .font(font_bold(12.2))
                                .color(TEXT),
                        )
                        .wrap(),
                    );
                });
                ui.add_space(4.0);
                if btn_small(ui, "Dismiss", ButtonKind::Secondary, true).clicked() {
                    self.router_error = None;
                }
            });
            ui.add_space(8.0);
        }

        // ---------------------------------------------------------- settings
        card(ui, |ui| {
            card_header(
                ui,
                Icon::Sliders,
                BLUE,
                "Router Settings",
                "The router reacts to a real HTTP 429 quota error in the client log (or a numeric remaining count at or below the safety margin).",
            );
            ui.add_space(6.0);
            egui::Grid::new("wb_router_cfg_grid")
                .num_columns(4)
                .spacing([16.0, 10.0])
                .show(ui, |ui| {
                    let field = |ui: &mut Ui, label: &str| {
                        ui.label(RichText::new(label).font(font_xbold(10.5)).color(MUTED));
                    };
                    field(ui, "Routing mode");
                    egui::ComboBox::from_id_salt("router_mode")
                        .width(250.0)
                        .selected_text(self.router_cfg.mode_label())
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.router_cfg.mode,
                                crate::router::MODE_FREE_QUOTA.to_string(),
                                "Auto router on free quota",
                            );
                            ui.selectable_value(
                                &mut self.router_cfg.mode,
                                crate::router::MODE_CREDIT.to_string(),
                                "Auto router on credit",
                            );
                        });
                    field(ui, "Mode behavior");
                    ui.label(
                        RichText::new(if self.router_cfg.mode_is_credit() {
                            "Rotate when paid credits are exhausted"
                        } else {
                            "Rotate on free quota exhaustion; opt in accounts below to use credits"
                        })
                        .font(font_regular(11.0))
                        .color(MUTED),
                    );
                    ui.end_row();

                    field(ui, "Tracked free model");
                    let model_edition = self.router_cfg.edition_value();
                    let model_custom = self.router_cfg.custom_dir_opt().map(str::to_string);
                    let model_custom_ref = model_custom.as_deref();
                    let model_choices = quota::free_model_choices(model_edition, model_custom_ref);
                    let selected_model_name = quota::display_name_for(
                        &self.router_cfg.model,
                        model_edition,
                        model_custom_ref,
                    );
                    egui::ComboBox::from_id_salt("router_model")
                        .width(250.0)
                        .selected_text(selected_model_name)
                        .show_ui(ui, |ui| {
                            for (key, name) in model_choices {
                                ui.selectable_value(
                                    &mut self.router_cfg.model,
                                    key.clone(),
                                    format!("{name}  ({key})"),
                                );
                            }
                        });
                    if let Some(entry) = quota::model_entry(
                        &self.router_cfg.model,
                        model_edition,
                        model_custom_ref,
                    ) {
                        field(ui, "Paid credit model");
                        ui.label(
                            RichText::new(match &entry.paid_id {
                                Some(paid_id) => format!("{paid_id} (combined with free quota)"),
                                None => "Not mapped by WorkBuddy product config".to_string(),
                            })
                            .font(font_regular(11.0))
                            .color(MUTED),
                        );
                    }
                    ui.end_row();
                    field(ui, "Poll interval");
                    ui.horizontal(|ui| {
                        drag_u64(ui, &mut self.router_cfg.poll_interval_sec, 10..=3600);
                        ui.label(
                            RichText::new("seconds")
                                .font(font_regular(11.0))
                                .color(MUTED),
                        );
                    });
                    field(ui, "Min credits for paid");
                    ui.horizontal(|ui| {
                        drag_f64(ui, &mut self.router_cfg.min_credit_balance, 0.0..=100000.0);
                        ui.label(
                            RichText::new("credits (lower balances are skipped)")
                                .font(font_regular(11.0))
                                .color(MUTED),
                        );
                    });
                    ui.end_row();

                    field(ui, "Safety margin");
                    ui.horizontal(|ui| {
                        drag_i64(ui, &mut self.router_cfg.safety_margin, 0..=10000);
                        ui.label(
                            RichText::new("remaining requests")
                                .font(font_regular(11.0))
                                .color(MUTED),
                        );
                    });
                    field(ui, "Cooldown per account");
                    ui.horizontal(|ui| {
                        drag_u64(ui, &mut self.router_cfg.cooldown_sec, 0..=86400);
                        ui.label(
                            RichText::new("seconds")
                                .font(font_regular(11.0))
                                .color(MUTED),
                        );
                    });
                    ui.end_row();

                    field(ui, "Max switches / day");
                    ui.horizontal(|ui| {
                        drag_u64(ui, &mut self.router_cfg.max_switches_per_day, 0..=100);
                        ui.label(
                            RichText::new("0 = unlimited")
                                .font(font_regular(11.0))
                                .color(MUTED),
                        );
                    });
                    field(ui, "Debug port");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::DragValue::new(&mut self.router_cfg.debug_port)
                                .range(1024..=65535)
                                .speed(1.0),
                        );
                        ui.label(
                            RichText::new("for auto-continue")
                                .font(font_regular(11.0))
                                .color(MUTED),
                        );
                    });
                    ui.end_row();
                });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Continue prompt")
                        .font(font_xbold(10.5))
                        .color(MUTED),
                );
                let _ = text_input(
                    ui,
                    &mut self.router_cfg.continue_prompt,
                    "Leave blank to use the default continue prompt",
                    420.0,
                );
            });
            ui.add_space(8.0);
            inset_frame().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    let _ = check_row(ui, &mut self.router_cfg.instant_trigger, "React instantly");
                    let _ = check_row(ui, &mut self.router_cfg.resume_session, "Hand off conversation");
                    let _ = check_row(ui, &mut self.router_cfg.restart_app, "Restart client");
                });
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    let _ = check_row(ui, &mut self.router_cfg.restore_chat, "Reopen exact chat");
                    let _ = check_row(ui, &mut self.router_cfg.auto_continue, "Auto-continue task");
                    let _ = check_row(ui, &mut self.router_cfg.dry_run, "Dry run");
                });
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    let _ = check_row(
                        ui,
                        &mut self.router_cfg.resume_monitor,
                        "Auto-start monitor on next launch",
                    );
                });
            });
            ui.add_space(8.0);
            inset_frame().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Paid credit fallback")
                            .font(font_xbold(10.5))
                            .color(MUTED),
                    );
                    ui.label(
                        RichText::new(
                            "Accounts that continue on paid credits after their free quota is exhausted",
                        )
                        .font(font_regular(11.0))
                        .color(MUTED),
                    );
                });
                ui.add_space(3.0);
                let accounts = self.router_accounts.clone();
                if accounts.is_empty() {
                    ui.label(
                        RichText::new("Refresh Quota to load saved accounts before opting in.")
                            .font(font_regular(11.3))
                            .color(MUTED),
                    );
                } else {
                    ui.horizontal_wrapped(|ui| {
                        for acc in &accounts {
                            let uid = acc.uid.clone();
                            let label = account_display_name(&acc.email, &acc.uid);
                            let mut checked =
                                self.router_cfg.credit_uids.iter().any(|u| u == &uid);
                            if check_row(ui, &mut checked, &label) {
                                if checked {
                                    if !self.router_cfg.credit_uids.iter().any(|u| u == &uid) {
                                        self.router_cfg.credit_uids.push(uid);
                                    }
                                } else {
                                    self.router_cfg.credit_uids.retain(|u| u != &uid);
                                }
                            }
                        }
                    });
                }
            });
            ui.add_space(10.0);
            let mut save_clicked = false;
            let mut refresh_clicked = false;
            let mut check_now_clicked = false;
            let mut start_clicked = false;
            let mut stop_clicked = false;
            let status_busy = self.is_busy("router");
            let check_busy = self.is_busy("checknow");
            ui.horizontal_wrapped(|ui| {
                if btn_icon(ui, Icon::Check, "Save Settings", ButtonKind::Primary, true).clicked() {
                    save_clicked = true;
                }
                if btn_small_icon(
                    ui,
                    Icon::Refresh,
                    if status_busy { "Refreshing..." } else { "Refresh Quota" },
                    ButtonKind::Secondary,
                    !status_busy,
                )
                .clicked()
                {
                    refresh_clicked = true;
                }
                if btn_small_icon(
                    ui,
                    Icon::Bolt,
                    if check_busy { "Checking..." } else { "Check Now" },
                    ButtonKind::Secondary,
                    !check_busy,
                )
                .clicked()
                {
                    check_now_clicked = true;
                }
                if !self.monitor_running {
                    if btn_small_icon(ui, Icon::Play, "Start Monitor", ButtonKind::Gold, true).clicked()
                    {
                        start_clicked = true;
                    }
                } else if btn_small_icon(ui, Icon::Stop, "Stop Monitor", ButtonKind::Danger, true)
                    .clicked()
                {
                    stop_clicked = true;
                }
                if self.monitor_running {
                    let _ = pill_icon(ui, Icon::Router, "Monitor running", GREEN);
                } else {
                    let _ = pill(ui, "Monitor stopped", MUTED);
                }
                if self.router_cfg.dry_run {
                    let _ = pill_icon(ui, Icon::Shield, "Dry run", GOLD);
                }
            });
            if save_clicked {
                self.save_router_settings();
            }
            if refresh_clicked {
                self.refresh_router_status();
            }
            if check_now_clicked {
                self.check_now();
            }
            if start_clicked {
                self.start_monitor();
            }
            if stop_clicked {
                self.stop_monitor();
            }
            if self.monitor_running {
                ui.add_space(4.0);
                ui.label(
                    RichText::new("The monitor is running in the background. Settings changes apply immediately; Save Settings also keeps them for the next launch.")
                        .font(font_regular(11.3))
                        .color(MUTED),
                );
            }
        });
        ui.add_space(14.0);

        // ------------------------------------------------------------- status
        card(ui, |ui| {
            card_header(
                ui,
                Icon::Router,
                BLUE,
                "Router Status",
                "The most recent router evaluation. Status refreshes automatically every 10 seconds.",
            );
            ui.add_space(6.0);
            if let Some(decision) = self.router_decision.clone() {
                let action = decision
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("stay");
                let (fg, _bg) = decision_action_style(action);
                let label = match action {
                    "switch" => "Switch ready",
                    "use_credit" => "Use credits",
                    "use_free" => "Back to free",
                    "none" => "No candidate",
                    "error" => "Error",
                    "dry_run" => "Dry run",
                    _ => "Stay",
                };
                let model_name = decision
                    .get("model_name")
                    .and_then(Value::as_str)
                    .unwrap_or(&self.router_cfg.model)
                    .to_string();
                let limit_text = if self.router_cfg.max_switches_per_day > 0 {
                    format!(" / {}", self.router_cfg.max_switches_per_day)
                } else {
                    " (unlimited)".to_string()
                };
                ui.horizontal_wrapped(|ui| {
                    let _ = pill_icon(
                        ui,
                        if action == "switch" { Icon::Bolt } else { Icon::Shield },
                        label,
                        fg,
                    );
                    let _ = pill(
                        ui,
                        &quota::display_name_for(
                            &model_name,
                            self.router_cfg.edition_value(),
                            self.router_cfg.custom_dir_opt(),
                        ),
                        GREEN_LIGHT,
                    );
                    if let Some(mode) = decision.get("mode_label").and_then(Value::as_str) {
                        let _ = pill(ui, mode, BLUE);
                    }
                    if decision.get("using_credit").and_then(Value::as_bool) == Some(true) {
                        let _ = pill(ui, "Using credits", GOLD);
                    }
                    if decision.get("using_free").and_then(Value::as_bool) == Some(true) {
                        let _ = pill(ui, "Using free quota", GREEN_LIGHT);
                    }
                    if decision.get("credit_exhausted").and_then(Value::as_bool) == Some(true) {
                        let _ = pill(ui, "Credits exhausted", DANGER);
                    }
                    let _ = pill(
                        ui,
                        &format!("Switches today: {}{}", self.router_switches_today, limit_text),
                        TEXT_SOFT,
                    );
                    if decision.get("dry_run").and_then(Value::as_bool) == Some(true) {
                        let _ = pill(ui, "Decision only", GOLD);
                    }
                });
                ui.add_space(6.0);
                let reason = decision
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("No decision yet.");
                ui.add(
                    egui::Label::new(
                        RichText::new(reason)
                            .font(font_bold(13.2))
                            .color(TEXT),
                    )
                    .wrap(),
                );
                ui.add_space(6.0);

                let current_email = decision
                    .get("current_email")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let current_uid = decision
                    .get("current_uid")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let mut lines: Vec<(String, String)> = Vec::new();
                lines.push((
                    "Current account".to_string(),
                    if current_email.is_empty() && current_uid.is_empty() {
                        "Not detected".to_string()
                    } else {
                        format!(
                            "{} ({})",
                            if current_email.is_empty() { current_uid } else { current_email },
                            short_id(current_uid)
                        )
                    },
                ));
                if action == "switch" {
                    let target_email = decision
                        .get("target_email")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let target_uid = decision
                        .get("target_uid")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    lines.push((
                        "Target account".to_string(),
                        format!("{} ({})", target_email, short_id(target_uid)),
                    ));
                }
                if action == "switch" || action == "use_credit" || action == "use_free" {
                    if let Some(target_model) = decision
                        .get("target_model_name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        lines.push(("Target model".to_string(), target_model.to_string()));
                    }
                }
                if let Some(session) = decision.get("session").filter(|s| !s.is_null()) {
                    let title = session.get("title").and_then(Value::as_str).unwrap_or("");
                    let id = session.get("id").and_then(Value::as_str).unwrap_or("");
                    if !id.is_empty() {
                        lines.push((
                            "Resume conversation".to_string(),
                            format!(
                                "{} ({})",
                                if title.is_empty() { "(untitled)" } else { title },
                                short_id(id)
                            ),
                        ));
                    }
                }
                let interrupted = decision
                    .get("interrupted_session_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !interrupted.is_empty() {
                    lines.push(("Interrupted session".to_string(), short_id(interrupted)));
                }
                if let Some(ok) = decision.get("switch_ok").and_then(Value::as_bool) {
                    let msg = decision
                        .get("switch_message")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    lines.push((
                        "Last switch".to_string(),
                        format!("{} {}", if ok { "OK:" } else { "Failed:" }, msg),
                    ));
                }
                inset_frame().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    egui::Grid::new("wb_router_status_grid")
                        .num_columns(2)
                        .spacing([18.0, 6.0])
                        .show(ui, |ui| {
                            for (label, value) in lines {
                                ui.label(
                                    RichText::new(&label).font(font_xbold(10.5)).color(MUTED),
                                );
                                let value_color = if label == "Last switch"
                                    && value.starts_with("Failed:")
                                {
                                    DANGER
                                } else {
                                    TEXT
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(value)
                                            .font(font_bold(12.0))
                                            .color(value_color),
                                    )
                                    .wrap(),
                                );
                                ui.end_row();
                            }
                        });
                });

                let candidates = decision
                    .get("candidates")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if !candidates.is_empty() {
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("Candidates")
                                .font(font_xbold(10.5))
                                .color(MUTED),
                        );
                        for c in candidates {
                            let email = c.get("email").and_then(Value::as_str).unwrap_or("-");
                            let remaining = c.get("remaining").and_then(Value::as_i64);
                            let text = match remaining {
                                Some(n) => format!("{} ({n} left)", truncate(email, 26)),
                                None => format!("{} (unknown quota)", truncate(email, 26)),
                            };
                            let _ = pill(ui, &text, GREEN_LIGHT);
                        }
                    });
                }
                let skipped = decision
                    .get("skipped")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if !skipped.is_empty() {
                    ui.add_space(4.0);
                    let text = skipped
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ");
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("Skipped: {text}"))
                                .font(font_regular(11.5))
                                .color(MUTED),
                        )
                        .wrap(),
                    );
                }
            } else {
                empty_state(
                    ui,
                    Icon::Router,
                    BLUE,
                    "Evaluating current account quota...",
                    "Click Refresh Quota or Check Now if this takes longer than expected.",
                );
            }
        });
        ui.add_space(14.0);

        // ----------------------------------------------- accounts & credits
        let accounts = self.router_accounts.clone();
        let credits = self.credits.clone();
        let model_key = self.router_cfg.model.clone();
        let model_display = quota::display_name_for(
            &model_key,
            self.router_cfg.edition_value(),
            self.router_cfg.custom_dir_opt(),
        );
        let mut rows: Vec<MergedAccountRow> = Vec::with_capacity(accounts.len().max(credits.len()));
        for acc in &accounts {
            rows.push(MergedAccountRow {
                uid: acc.uid.clone(),
                email: account_display_name(&acc.email, &acc.uid),
                is_current: acc.is_current,
                quota: acc.model_state(&model_key).cloned(),
                credit: credits.iter().find(|c| c.uid == acc.uid).cloned(),
            });
        }
        for c in &credits {
            if rows.iter().any(|r| r.uid == c.uid) {
                continue;
            }
            rows.push(MergedAccountRow {
                uid: c.uid.clone(),
                email: account_display_name(&c.email, &c.uid),
                is_current: false,
                quota: None,
                credit: Some(c.clone()),
            });
        }

        let total_credits: f64 = credits
            .iter()
            .filter_map(crate::credits::balance_value)
            .sum();
        let known_balances = credits
            .iter()
            .filter(|c| crate::credits::balance_value(c).is_some())
            .count();
        let unavailable_balances = credits.len().saturating_sub(known_balances);
        let free_available = rows
            .iter()
            .filter(|r| {
                r.quota
                    .as_ref()
                    .map(|q| quota_state_info(q).0 == "Available")
                    .unwrap_or(false)
            })
            .count();
        let claimed = credits
            .iter()
            .filter(|c| matches!(c.checkin_state.as_str(), "claimed" | "claimed_delayed"))
            .count();
        let already = credits
            .iter()
            .filter(|c| c.checkin_state == "already_checked_in")
            .count();
        let failed = credits
            .iter()
            .filter(|c| c.checkin_state == "failed")
            .count();
        let checked_today = claimed + already;

        let total_sub = if credits.is_empty() {
            "No balances loaded yet".to_string()
        } else if unavailable_balances > 0 {
            format!("across {known_balances} account(s) · {unavailable_balances} unavailable")
        } else {
            format!("across {known_balances} account(s)")
        };
        let checkin_sub = if credits.is_empty() {
            "No check-in data yet".to_string()
        } else if failed > 0 {
            format!("{claimed} claimed · {already} already in · {failed} failed")
        } else {
            format!("{claimed} claimed · {already} already in")
        };

        let mut refresh_credits_clicked = false;
        let mut checkin_clicked = false;
        let checkin_busy = self.is_busy("checkin");
        let credits_busy = self.is_busy("credits");
        let checkin_summary_available = self.checkin_summary.is_some();
        let credits_loaded = self.credits_loaded;
        card(ui, |ui| {
            card_header_row(
                ui,
                Icon::Gem,
                GOLD,
                "Accounts & Credits",
                "Free-model quota, paid credit balance and daily check-in for every saved account.",
                |ui| {
                    if btn_icon(
                        ui,
                        Icon::Gem,
                        if checkin_busy {
                            "Checking in..."
                        } else {
                            "Daily Check-in"
                        },
                        ButtonKind::Primary,
                        !checkin_busy && !credits_busy,
                    )
                    .clicked()
                    {
                        checkin_clicked = true;
                    }
                    if btn_small_icon(
                        ui,
                        Icon::Refresh,
                        if credits_busy {
                            "Refreshing..."
                        } else {
                            "Refresh Credits"
                        },
                        ButtonKind::Secondary,
                        !credits_busy && !checkin_busy,
                    )
                    .clicked()
                    {
                        refresh_credits_clicked = true;
                    }
                    if checkin_summary_available
                        && btn_small(ui, "View Summary", ButtonKind::Secondary, true).clicked()
                    {
                        self.close_all_other_modals(ModalKind::Checkin);
                        self.checkin_open = true;
                    }
                },
            );
            ui.add_space(8.0);
            if rows.is_empty() {
                if credits_loaded {
                    empty_state(
                        ui,
                        Icon::Gem,
                        GOLD,
                        "No saved accounts for quota or credit checks",
                        "Log into WorkBuddy at least once so a saved login exists for this edition, then click Refresh Quota.",
                    );
                } else {
                    empty_state(
                        ui,
                        Icon::Gem,
                        GOLD,
                        "No saved accounts or credit data yet",
                        "Click Refresh Quota or Refresh Credits to read saved logins, their free-model quota state and paid balances.",
                    );
                }
            } else {
                // Summary strip: total credits across accounts + at-a-glance counters.
                let stat_w = ((ui.available_width() - 16.0) / 3.0).clamp(140.0, 320.0);
                ui.horizontal_wrapped(|ui| {
                    credit_stat(
                        ui,
                        stat_w,
                        "Total credits",
                        &format!("{} cr", format_total_credits(total_credits)),
                        GOLD,
                        &total_sub,
                    );
                    credit_stat(
                        ui,
                        stat_w,
                        "Free quota available",
                        &format!("{free_available} / {}", rows.len()),
                        GREEN_LIGHT,
                        &format!("accounts for {}", truncate(&model_display, 26)),
                    );
                    credit_stat(
                        ui,
                        stat_w,
                        "Checked in today",
                        &format!("{checked_today} / {}", credits.len()),
                        BLUE,
                        &checkin_sub,
                    );
                });
                ui.add_space(10.0);

                if credits.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        let _ = pill(ui, "No credit data loaded yet", GOLD);
                        ui.label(
                            RichText::new(
                                "Click Refresh Credits to fetch paid balances and check-in status.",
                            )
                            .font(font_regular(11.3))
                            .color(MUTED),
                        );
                    });
                    ui.add_space(6.0);
                }

                let total_w = tbl_total_width();
                let body_h = rows.len() as f32 * TBL_ROW_H;
                let table_h = TBL_GROUP_H + TBL_HEAD_H + body_h;
                let wanted = table_h
                    .min(452.0)
                    .max(TBL_GROUP_H + TBL_HEAD_H + TBL_ROW_H);
                let viewport_w = ui.available_width();
                ui.allocate_ui_with_layout(
                    egui::Vec2::new(viewport_w, wanted),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        egui::ScrollArea::both()
                            .id_salt("wb_accounts_credits_scroll")
                            .max_height(wanted)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                draw_merged_table(ui, &rows, total_w);
                            });
                    },
                );
            }
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                let _ = icon_tile(ui, Icon::Lock, MUTED, 22.0);
                ui.add(
                    egui::Label::new(
                        RichText::new("Reading encrypted saved credentials needs the WorkBuddy client running on Windows so its at-rest key can be located in memory. Errors are reported in English without exposing secrets.")
                            .font(font_regular(11.2))
                            .color(MUTED),
                    )
                    .wrap(),
                );
            });
        });
        ui.add_space(14.0);

        // ------------------------------------------------ cross-device sync
        let mut sync_now_clicked = false;
        let mut sync_toggled = false;
        let sync_busy = self.is_busy("quota_sync");
        card(ui, |ui| {
            card_header_row(
                ui,
                Icon::Link,
                BLUE,
                "Cross-device quota sync",
                "Share exhausted-account reset times and per-device usage totals between your PC and laptop through a private GitHub Gist (uses the gh CLI login).",
                |ui| {
                    if btn_small_icon(
                        ui,
                        Icon::Refresh,
                        if sync_busy { "Syncing..." } else { "Sync now" },
                        ButtonKind::Secondary,
                        !sync_busy,
                    )
                    .clicked()
                    {
                        sync_now_clicked = true;
                    }
                },
            );
            ui.add_space(6.0);
            let mut enabled = self.quota_sync.enabled;
            if check_row(ui, &mut enabled, "Sync quota caps through GitHub Gist") {
                self.quota_sync.enabled = enabled;
                sync_toggled = true;
                if enabled {
                    sync_now_clicked = true;
                }
            }
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if self.quota_sync.gist_id.trim().is_empty() {
                    let _ = pill(ui, "Not connected", MUTED);
                    ui.label(
                        RichText::new("Sync now creates a private gist in your GitHub account; another PC reuses it automatically when gh is signed in to the same account.")
                            .font(font_regular(11.3))
                            .color(MUTED),
                    );
                } else {
                    let _ = pill_icon(ui, Icon::Check, "Gist connected", GREEN_LIGHT);
                    ui.label(
                        RichText::new(format!("gist {}", self.quota_sync.gist_id))
                            .font(font_regular(11.3))
                            .color(MUTED),
                    );
                }
                if self.quota_sync.last_sync_ms > 0.0 {
                    let when = Local
                        .timestamp_millis_opt(self.quota_sync.last_sync_ms as i64)
                        .single()
                        .map(|dt| dt.format("%H:%M:%S").to_string())
                        .unwrap_or_else(|| "-".to_string());
                    ui.label(
                        RichText::new(format!("Last sync: {when}"))
                            .font(font_regular(11.3))
                            .color(TEXT_SOFT),
                    );
                }
            });
            if !self.quota_sync.last_error.trim().is_empty() {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    let _ = pill_icon(ui, Icon::Warning, "Sync error", DANGER);
                    ui.label(
                        RichText::new(&self.quota_sync.last_error)
                            .font(font_regular(11.3))
                            .color(NORI_DANGER_TEXT),
                    );
                });
            }
        });

        if checkin_clicked {
            self.refresh_credits(true);
        }
        if refresh_credits_clicked {
            self.refresh_credits(false);
        }
        if sync_toggled {
            self.save_quota_sync_settings();
        }
        if sync_now_clicked {
            self.refresh_quota_sync(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn total_credits_formatting_groups_thousands_and_keeps_cents() {
        assert_eq!(format_total_credits(0.0), "0");
        assert_eq!(format_total_credits(340.0), "340");
        assert_eq!(format_total_credits(3890.69), "3,890.69");
        assert_eq!(format_total_credits(1234.5), "1,234.50");
        assert_eq!(format_total_credits(1234567.891), "1,234,567.89");
        assert_eq!(format_total_credits(f64::NAN), "0");
    }

    #[test]
    fn merged_table_columns_and_groups_line_up() {
        assert_eq!(TBL_HEADERS.len(), TBL_COLS.len());
        let mut covered = 0usize;
        for (first, count, _) in TBL_GROUPS {
            assert_eq!(first, covered, "groups must be contiguous");
            covered += count;
        }
        assert_eq!(covered, TBL_COLS.len());
        assert!(tbl_total_width() > 1000.0);
    }
}
