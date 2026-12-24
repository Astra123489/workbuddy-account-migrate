//! Usage Dashboard tab: approximate credits, savings, activity heatmap, daily
//! quests derived from real usage, model and recent-day breakdowns.

use super::*;
use chrono::Duration as CDuration;
use eframe::egui::{Align, CornerRadius, Layout, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};

fn total_credits(totals: &usage::UsageTotals) -> f64 {
    totals.total_credits()
}

fn period_card(ui: &mut Ui, width: f32, label: &str, totals: &usage::UsageTotals, accent: Color32) {
    // Nori Stat card: card surface, 12px radius, hairline border, muted label,
    // 24px bold value and quiet supporting lines.
    const HEIGHT: f32 = 148.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, HEIGHT), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter();
    let radius = CornerRadius::same(RADIUS_LG);
    painter.rect_filled(rect, radius, CARD);
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, BORDER),
        StrokeKind::Inside,
    );
    let left = rect.left() + 16.0;
    let hovered = resp.hovered();
    if hovered {
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(1.0, mix(CARD, accent, 0.55)),
            StrokeKind::Inside,
        );
    }
    painter.text(
        Pos2::new(left, rect.top() + 14.0),
        egui::Align2::LEFT_TOP,
        label,
        font_bold(11.5),
        MUTED,
    );
    painter.text(
        Pos2::new(left, rect.top() + 34.0),
        egui::Align2::LEFT_TOP,
        format!("~{} cr", usage::format_credits(total_credits(totals))),
        font_bold(24.0),
        NORI_TEXT_STRONG,
    );
    painter.text(
        Pos2::new(left, rect.top() + 68.0),
        egui::Align2::LEFT_TOP,
        format!("approx. {}", usage::format_usd(totals.total_usd())),
        font_regular(11.5),
        GOLD,
    );
    painter.hline(
        rect.left() + 16.0..=rect.right() - 16.0,
        rect.top() + 92.0,
        Stroke::new(1.0, NORI_BORDER_SUBTLE),
    );
    painter.text(
        Pos2::new(left, rect.top() + 99.0),
        egui::Align2::LEFT_TOP,
        format!(
            "Paid {} · Free est. {}",
            usage::format_credits(totals.credits_used),
            usage::format_credits(totals.free_value)
        ),
        font_regular(10.8),
        MUTED,
    );
    painter.text(
        Pos2::new(left, rect.top() + 115.0),
        egui::Align2::LEFT_TOP,
        format!(
            "{} calls · {} tokens",
            totals.calls,
            usage::format_tokens(totals.total_tokens())
        ),
        font_regular(10.8),
        TEXT_SOFT,
    );
    painter.text(
        Pos2::new(left, rect.top() + 131.0),
        egui::Align2::LEFT_TOP,
        format!("Saved ~{}", usage::format_usd(totals.saved_usd())),
        font_bold(10.8),
        GREEN_LIGHT,
    );
    resp.on_hover_text(format!(
        "{label}\nApproximate value: {} credits ({})\nPaid credits: {}\nFree estimate: {} credits\nCalls: {}\nSaved: ~{}",
        usage::format_credits(total_credits(totals)),
        usage::format_usd(totals.total_usd()),
        usage::format_credits(totals.credits_used),
        usage::format_credits(totals.free_value),
        totals.calls,
        usage::format_usd(totals.saved_usd())
    ));
}

fn metric_value(totals: &usage::UsageTotals, metric: Metric) -> f64 {
    match metric {
        Metric::Credits => totals.total_credits(),
        Metric::Tokens => totals.total_tokens() as f64,
    }
}

fn heat_thresholds(report: &UsageReport, metric: Metric) -> Vec<f64> {
    let mut values: Vec<f64> = report
        .days
        .values()
        .map(|totals| metric_value(totals, metric))
        .filter(|value| *value > 0.0)
        .collect();
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    if values.is_empty() {
        return Vec::new();
    }
    [0.20_f64, 0.40, 0.65, 0.85]
        .iter()
        .map(|q| {
            let idx = (q * (values.len() as f64 - 1.0)).round() as usize;
            values[idx.min(values.len() - 1)]
        })
        .collect()
}

fn heat_level(value: f64, thresholds: &[f64]) -> usize {
    if value <= 0.0 {
        return 0;
    }
    let mut level = 1usize;
    for threshold in thresholds {
        if value > *threshold {
            level += 1;
        } else {
            break;
        }
    }
    level.min(HEAT_COLORS.len() - 1)
}

fn day_tooltip(day: NaiveDate, totals: Option<&usage::UsageTotals>) -> String {
    let date_line = day.format("%A, %B %d, %Y").to_string();
    let Some(totals) = totals else {
        return format!("{date_line}\nNo recorded usage");
    };
    format!(
        "{date_line}\nValue: {} credits (paid {}, free estimate {})\nTokens: {} ({} new, {} cached, {} output)\nSaved: ~{} ({} calls)",
        usage::format_credits(totals.total_credits()),
        usage::format_credits(totals.credits_used),
        usage::format_credits(totals.free_value),
        usage::format_tokens(totals.total_tokens()),
        usage::format_tokens(totals.uncached_tokens),
        usage::format_tokens(totals.cached_tokens),
        usage::format_tokens(totals.output_tokens),
        usage::format_usd(totals.saved_usd()),
        totals.calls
    )
}

/// Paints the 53-week activity heatmap and returns `(hovered_day_key, tooltip)`
/// when the pointer is over a real calendar cell.
fn heatmap_widget(ui: &mut Ui, report: &UsageReport, metric: Metric) -> Option<(String, String)> {
    const WEEKS: usize = 53;
    let today = usage::local_today();
    let start = usage::heatmap_start(today);
    let thresholds = heat_thresholds(report, metric);
    let left = 30.0_f32;
    let top = 20.0_f32;
    let width = ui.available_width().max(320.0);
    let step = ((width - left - 4.0) / WEEKS as f32).clamp(11.0, 19.0);
    let cell = (step - 3.0).max(6.0);
    let height = top + step * 7.0 + 6.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let mut hovered: Option<(String, String)> = None;
    let pointer = resp.hover_pos();
    if let Some(pos) = pointer {
        if pos.x >= rect.left() + left && pos.y >= rect.top() + top {
            let col = ((pos.x - rect.left() - left) / step).floor() as isize;
            let row = ((pos.y - rect.top() - top) / step).floor() as isize;
            if (0..WEEKS as isize).contains(&col) && (0..7).contains(&row) {
                let cell_left = rect.left() + left + col as f32 * step;
                let cell_top = rect.top() + top + row as f32 * step;
                if pos.x <= cell_left + cell && pos.y <= cell_top + cell {
                    let day = start + CDuration::weeks(col as i64) + CDuration::days(row as i64);
                    if day <= today {
                        let key = day.format("%Y-%m-%d").to_string();
                        let tip = day_tooltip(day, report.days.get(&key));
                        hovered = Some((key, tip));
                    }
                }
            }
        }
    }
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        for col in 0..WEEKS {
            let x = rect.left() + left + col as f32 * step;
            if col % 4 == 0 {
                // Month label above the first week column of that month.
                if let Some(first_day) =
                    (0..7).map(|r| start + CDuration::weeks(col as i64) + CDuration::days(r)).find(|d| d.day() <= 7)
                {
                    if first_day <= today + CDuration::days(6) {
                        painter.text(
                            Pos2::new(x, rect.top() + 2.0),
                            egui::Align2::LEFT_TOP,
                            first_day.format("%b").to_string(),
                            font_bold(9.5),
                            MUTED,
                        );
                    }
                }
            }
            for row in 0..7 {
                let day = start + CDuration::weeks(col as i64) + CDuration::days(row as i64);
                let y = rect.top() + top + row as f32 * step;
                let cell_rect = Rect::from_min_size(Pos2::new(x, y), Vec2::splat(cell));
                let key = day.format("%Y-%m-%d").to_string();
                let is_hover = hovered.as_ref().map(|(k, _)| k == &key).unwrap_or(false);
                let color = if day > today {
                    Color32::from_rgba_unmultiplied(31, 34, 31, 120)
                } else {
                    let level = report
                        .days
                        .get(&key)
                        .map(|totals| heat_level(metric_value(totals, metric), &thresholds))
                        .unwrap_or(0);
                    HEAT_COLORS[level]
                };
                painter.rect_filled(cell_rect, CornerRadius::same(3), color);
                if is_hover && day <= today {
                    painter.rect_stroke(
                        cell_rect,
                        CornerRadius::same(3),
                        Stroke::new(1.6, TEXT),
                        StrokeKind::Inside,
                    );
                }
            }
        }
        // Weekday labels.
        for (row, label) in [(1usize, "Mon"), (3, "Wed"), (5, "Fri")] {
            painter.text(
                Pos2::new(rect.left() + 2.0, rect.top() + top + row as f32 * step + cell * 0.5),
                egui::Align2::LEFT_CENTER,
                label,
                font_bold(9.5),
                MUTED,
            );
        }
    }
    hovered
}

fn quest_row(ui: &mut Ui, label: &str, hint: &str, done: bool, progress: f32, accent: Color32) -> bool {
    let clicked = ui
        .scope(|ui| {
            let width = ui.available_width();
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 38.0), Sense::click());
            if ui.is_rect_visible(rect) {
                let painter = ui.painter();
                painter.rect_filled(rect, CornerRadius::same(RADIUS_MD), CARD);
                painter.rect_stroke(
                    rect,
                    CornerRadius::same(RADIUS_MD),
                    Stroke::new(1.0, NORI_BORDER_SUBTLE),
                    StrokeKind::Inside,
                );
                let tile = Rect::from_center_size(
                    Pos2::new(rect.left() + 18.0, rect.center().y),
                    Vec2::splat(22.0),
                );
                paint_icon_tile(
                    painter,
                    tile,
                    if done { Icon::Check } else { Icon::Target },
                    if done { GREEN } else { accent },
                );
                painter.text(
                    Pos2::new(rect.left() + 36.0, rect.center().y - 6.0),
                    egui::Align2::LEFT_CENTER,
                    label,
                    font_bold(12.0),
                    if done { GREEN_LIGHT } else { TEXT },
                );
                painter.text(
                    Pos2::new(rect.left() + 36.0, rect.center().y + 8.0),
                    egui::Align2::LEFT_CENTER,
                    hint,
                    font_regular(10.6),
                    MUTED,
                );
                let bar_w = 86.0;
                let bar_rect = Rect::from_min_size(
                    Pos2::new(rect.right() - bar_w - 12.0, rect.center().y - 3.0),
                    Vec2::new(bar_w, 6.0),
                );
                painter.rect_filled(bar_rect, CornerRadius::same(3), NORI_TRACK);
                let frac = if done { 1.0 } else { progress.clamp(0.0, 1.0) };
                let fill_rect = Rect::from_min_size(
                    bar_rect.min,
                    Vec2::new((bar_w * frac).max(0.0), 6.0),
                );
                if frac > 0.0 {
                    painter.rect_filled(
                        fill_rect,
                        CornerRadius::same(3),
                        if done { GREEN } else { accent },
                    );
                }
            }
            resp.clicked()
        })
        .inner;
    clicked
}

impl QuestApp {
    pub(super) fn dashboard_tab(&mut self, ui: &mut Ui) {
        // Live token-speed readout: cheap tail read of the newest client log,
        // refreshed every two seconds while the dashboard is visible.
        if self.last_live_refresh.elapsed() >= Duration::from_secs(2) {
            self.last_live_refresh = Instant::now();
            self.live_speed = usage::live_speed(None, usage::unix_now_ms());
        }
        ui.ctx().request_repaint_after(Duration::from_millis(1000));
        let busy = self.is_busy("usage");
        let mut refresh_usage_clicked = false;
        let mut reload_cache_clicked = false;
        tab_header(
            ui,
            Icon::Dashboard,
            GREEN,
            "Usage Dashboard",
            "Approximate credit value, savings and activity from local WorkBuddy transcripts.",
            |ui| {
                if btn_icon(
                    ui,
                    Icon::Refresh,
                    if busy { "Scanning..." } else { "Refresh Usage" },
                    ButtonKind::Primary,
                    !busy,
                )
                .clicked()
                {
                    refresh_usage_clicked = true;
                }
                if btn_small(ui, "Reload Cache", ButtonKind::Secondary, !busy).clicked() {
                    reload_cache_clicked = true;
                }
            },
        );
        if refresh_usage_clicked {
            self.refresh_usage(false);
        }
        if reload_cache_clicked {
            self.refresh_usage(true);
        }

        let Some(report) = self.usage.clone() else {
            card(ui, |ui| {
                if busy {
                    empty_state(
                        ui,
                        Icon::Dashboard,
                        GREEN,
                        "Scanning local transcripts...",
                        "Reading WorkBuddy project transcripts and building the usage report.",
                    );
                } else {
                    empty_state(
                        ui,
                        Icon::Dashboard,
                        GREEN,
                        "No usage report loaded yet",
                        "Click Refresh Usage to scan local WorkBuddy transcripts. Nothing is uploaded; transcripts are only read.",
                    );
                }
            });
            return;
        };

        // ------------------------------------------------------- status pills
        ui.horizontal_wrapped(|ui| {
            let _ = pill_icon(
                ui,
                Icon::Database,
                &format!("{} file(s) scanned", report.files_scanned),
                GREEN_LIGHT,
            );
            if report.from_cache {
                let _ = pill_icon(ui, Icon::Clock, "Cached report", GOLD);
            } else {
                let _ = pill_icon(ui, Icon::Bolt, "Fresh scan", GREEN);
            }
            if !report.generated_at.is_empty() {
                let short: String = report.generated_at.chars().take(16).collect();
                let _ = pill(ui, &format!("Generated {}", short.replace('T', " ")), MUTED)
                    .on_hover_text(format!("Report generated at {}", report.generated_at));
            }
            if report.roots.is_empty() {
                let _ = pill(ui, "No transcript folder found yet", ORANGE);
            }
            for root in &report.missing_roots {
                let _ = pill(ui, &format!("Missing {}", truncate(root, 32)), DANGER)
                    .on_hover_text(root);
            }
            if !report.roots.is_empty() {
                let _ = pill(ui, &format!("{} root(s)", report.roots.len()), BLUE)
                    .on_hover_text(report.roots.join("\n"));
            }
        });
        ui.add_space(8.0);

        // ------------------------------------------------------ period cards
        let today = usage::local_today();
        let periods = report.period_totals(today);
        let labels = [
            ("today", "Today", GREEN),
            ("week", "Last 7 days", GREEN_LIGHT),
            ("month", "Last 30 days", BLUE),
            ("lifetime", "Lifetime", GOLD),
        ];
        let spacing = ui.spacing().item_spacing.x;
        let avail = ui.available_width();
        let card_w = ((avail - spacing * 3.0) / 4.0).max(160.0);
        ui.horizontal_wrapped(|ui| {
            for (key, label, accent) in labels {
                if let Some(totals) = periods.get(key) {
                    period_card(ui, card_w, label, totals, accent);
                }
            }
        });
        ui.add_space(8.0);

        let today_totals = periods.get("today").cloned().unwrap_or_default();
        let lifetime = periods.get("lifetime").cloned().unwrap_or_default();

        // ---------------------------------------------------- live token speed
        {
            let live = self.live_speed.clone();
            card(ui, |ui| {
                card_header(
                    ui,
                    Icon::Bolt,
                    GREEN_LIGHT,
                    "Live Token Speed",
                    "Latest completed local model call, read from WorkBuddy client logs and refreshed every 2 seconds.",
                );
                ui.add_space(5.0);
                if let Some(live) = &live {
                    ui.horizontal_wrapped(|ui| {
                        let accent = if live.active { GREEN } else { MUTED };
                        ui.label(
                            RichText::new(format!("{} tok/s", usage::format_tps(live.tokens_per_sec)))
                                .font(font_black(25.0))
                                .color(accent),
                        );
                        let _ = pill_icon(ui, Icon::Sparkle, &live.model, BLUE);
                        let (status, color) = if live.active {
                            (format!("Live ? {}s ago", live.age_secs), GREEN_LIGHT)
                        } else {
                            (format!("Idle ? last call {}s ago", live.age_secs), MUTED)
                        };
                        let _ = pill(ui, &status, color);
                    });
                    ui.label(
                        RichText::new(format!(
                            "{} output tokens in {:.1}s ? TTFT {} ms ? after first token {} tok/s",
                            live.output_tokens,
                            live.duration_ms as f64 / 1000.0,
                            live.ttft_ms,
                            usage::format_tps(live.generation_tokens_per_sec)
                        ))
                        .font(font_regular(11.6))
                        .color(MUTED),
                    );
                } else {
                    empty_state(
                        ui,
                        Icon::Bolt,
                        GREEN_LIGHT,
                        "No recent token-speed sample",
                        "Run a WorkBuddy model call and this readout updates automatically from the client logs.",
                    );
                }
            });
        }
        ui.add_space(14.0);

        // -------------------------------------------------------- daily quests
        let credits_loaded = self.credits_loaded;
        let checked_in_today = self
            .credits
            .iter()
            .any(|c| c.checked_in_today == Some(true) || matches!(c.checkin_state.as_str(), "claimed" | "claimed_delayed" | "already_checked_in"));
        let mut go_to_router = false;
        card(ui, |ui| {
            card_header(
                ui,
                Icon::Target,
                GOLD,
                "Daily Quests",
                "Real goals derived from today's recorded usage. Nothing here is simulated.",
            );
            ui.add_space(6.0);
            let today_credits = total_credits(&today_totals);
            let quests: [(&str, String, bool, f32, Color32); 4] = [
                (
                    "First Spark",
                    format!("Make at least 1 call today ({} so far)", today_totals.calls),
                    today_totals.calls >= 1,
                    (today_totals.calls as f32 / 1.0).min(1.0),
                    GREEN,
                ),
                (
                    "Warm Engine",
                    format!("Use 50 credits today ({})", usage::format_credits(today_credits)),
                    today_credits >= 50.0,
                    (today_credits / 50.0) as f32,
                    GREEN_LIGHT,
                ),
                (
                    "Power Surge",
                    format!("Use 500 credits today ({})", usage::format_credits(today_credits)),
                    today_credits >= 500.0,
                    (today_credits / 500.0) as f32,
                    GOLD,
                ),
                (
                    "Check-in Ritual",
                    if credits_loaded {
                        if checked_in_today {
                            "Daily check-in claimed on the Router tab".to_string()
                        } else {
                            "Claim today's check-in on the Router tab".to_string()
                        }
                    } else {
                        "Load credits on the Router tab to check in".to_string()
                    },
                    checked_in_today,
                    if checked_in_today { 1.0 } else { 0.0 },
                    BLUE,
                ),
            ];
            let completed = quests.iter().filter(|q| q.2).count();
            ui.horizontal(|ui| {
                let _ = pill_solid(ui, &format!("{completed} / 4 complete"), if completed == 4 { GOLD } else { GREEN });
                if completed < 4 {
                    ui.label(
                        RichText::new("Click the check-in quest to open the Router tab.")
                            .font(font_regular(11.5))
                            .color(MUTED),
                    );
                } else {
                    ui.label(
                        RichText::new("All daily quests cleared. See you tomorrow!")
                            .font(font_bold(11.5))
                            .color(GOLD),
                    );
                }
            });
            ui.add_space(6.0);
            for (index, (label, hint, done, progress, accent)) in quests.iter().enumerate() {
                if quest_row(ui, label, hint, *done, *progress, *accent) && index == 3 {
                    go_to_router = true;
                }
                ui.add_space(5.0);
            }
        });
        if go_to_router && self.tab != Tab::Router {
            self.tab = Tab::Router;
            self.on_tab_opened(Tab::Router);
        }
        ui.add_space(14.0);

        // ------------------------------------------------------- savings callout
        callout_frame(GOLD).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let _ = pill_solid(ui, "SAVINGS ~", GOLD);
                ui.label(
                    RichText::new(format!(
                        "Free model calls saved about {} ({} credits estimated) on top of {} paid credits. Total approximate value: {}.",
                        usage::format_usd(lifetime.saved_usd()),
                        usage::format_credits(lifetime.free_value),
                        usage::format_credits(lifetime.credits_used),
                        usage::format_usd(lifetime.total_usd())
                    ))
                    .font(font_bold(12.5))
                    .color(TEXT),
                );
            });
        });
        ui.add_space(14.0);

        // ----------------------------------------------------------- heatmap
        let mut metric_changed = false;
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Activity Calendar").font(font_xbold(16.5)).color(TEXT));
                ui.label(
                    RichText::new("53-week calendar ending today")
                        .font(font_regular(11.8))
                        .color(MUTED),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(index) = segmented(
                        ui,
                        "heat_metric",
                        &[
                            ("Credits", self.usage_metric == Metric::Credits),
                            ("Tokens", self.usage_metric == Metric::Tokens),
                        ],
                        true,
                    ) {
                        let next = if index == 0 { Metric::Credits } else { Metric::Tokens };
                        if next != self.usage_metric {
                            self.usage_metric = next;
                            metric_changed = true;
                        }
                    }
                });
            });
            ui.add_space(4.0);
            let hovered = heatmap_widget(ui, &report, self.usage_metric);
            if let Some((_, tip)) = hovered {
                self.heat_hover = Some(tip);
            } else if metric_changed {
                self.heat_hover = None;
            }
            ui.add_space(2.0);
            if let Some(tip) = &self.heat_hover {
                ui.add(
                    egui::Label::new(
                        RichText::new(tip.replace('\n', "  ·  "))
                            .font(font_bold(11.5))
                            .color(GREEN_LIGHT),
                    )
                    .wrap(),
                );
            } else {
                ui.label(
                    RichText::new("Hover a cell to inspect that day. Brighter green means heavier usage.")
                        .font(font_regular(11.5))
                        .color(MUTED),
                );
            }
            ui.horizontal(|ui| {
                ui.label(RichText::new("Less").font(font_regular(10.5)).color(MUTED));
                for color in HEAT_COLORS {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(11.0), Sense::hover());
                    ui.painter().rect_filled(rect, CornerRadius::same(3), color);
                }
                ui.label(RichText::new("More").font(font_regular(10.5)).color(MUTED));
            });
        });
        ui.add_space(14.0);

        // ------------------------------------------------------ model breakdown
        let model_rows = report.model_rows();
        card(ui, |ui| {
            card_header(
                ui,
                Icon::Sparkle,
                GREEN_LIGHT,
                "Usage by Model",
                "Paid credits come from recorded values; free calls are estimated with fitted DeepSeek-V4.1-Flash rates. Saved converts the free estimate at 117 credits = $1.",
            );
            ui.add_space(6.0);
            if model_rows.is_empty() {
                empty_state(
                    ui,
                    Icon::Sparkle,
                    GREEN_LIGHT,
                    "No model usage recorded",
                    "Once WorkBuddy transcripts contain usage records, each model appears here.",
                );
            } else {
                egui::ScrollArea::horizontal()
                    .id_salt("models_hscroll")
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        egui::Grid::new("wb_model_grid")
                            .num_columns(7)
                            .spacing([22.0, 7.0])
                            .striped(true)
                            .show(ui, |ui| {
                                for h in ["Model", "Calls", "Tokens", "Tok/s", "Paid (cr)", "Free (est.)", "Saved"] {
                                    ui.label(RichText::new(h).font(font_xbold(10.5)).color(MUTED));
                                }
                                ui.end_row();
                                for row in &model_rows {
                                    let t = &row.totals;
                                    let speed = report.speeds.get(&row.model);
                                    let speed_tip = match speed {
                                        Some(sp) if sp.calls > 0 => format!(
                                            "\nAvg speed: {} tok/s end-to-end ? {} tok/s after first token\nAvg TTFT: {:.0} ms ? {} timed call(s)",
                                            usage::format_tps(sp.tokens_per_sec()),
                                            usage::format_tps(sp.generation_tokens_per_sec()),
                                            sp.avg_ttft_ms(),
                                            sp.calls
                                        ),
                                        _ => "\nAvg speed: no timed client-log samples yet".to_string(),
                                    };
                                    let tip = format!(
                                        "{}\nTokens: {} ({} new, {} cached, {} output)\nPaid credits: {}\nEstimated free value: {}\nSaved: ~{}{}",
                                        row.model,
                                        t.total_tokens(),
                                        t.uncached_tokens,
                                        t.cached_tokens,
                                        t.output_tokens,
                                        usage::format_credits(t.credits_used),
                                        usage::format_credits(t.free_value),
                                        usage::format_usd(t.saved_usd()),
                                        speed_tip
                                    );
                                    ui.label(
                                        RichText::new(&row.model)
                                            .font(font_bold(12.2))
                                            .color(TEXT),
                                    )
                                    .on_hover_text(&tip);
                                    ui.label(
                                        RichText::new(format!("{}  ({} paid / {} free)", t.calls, t.paid_calls, t.free_calls))
                                            .font(font_regular(12.0))
                                            .color(TEXT_SOFT),
                                    )
                                    .on_hover_text(&tip);
                                    ui.label(
                                        RichText::new(usage::format_tokens(t.total_tokens()))
                                            .font(font_mono(11.5))
                                            .color(TEXT),
                                    )
                                    .on_hover_text(&tip);
                                    let speed_text = match speed {
                                        Some(sp) if sp.calls > 0 => {
                                            format!("{} tok/s", usage::format_tps(sp.tokens_per_sec()))
                                        }
                                        _ => "n/a".to_string(),
                                    };
                                    ui.label(
                                        RichText::new(speed_text)
                                            .font(font_mono(11.5))
                                            .color(if speed.is_some_and(|sp| sp.calls > 0) {
                                                GREEN_LIGHT
                                            } else {
                                                MUTED
                                            }),
                                    )
                                    .on_hover_text(&tip);
                                    ui.label(
                                        RichText::new(usage::format_credits(t.credits_used))
                                            .font(font_bold(12.0))
                                            .color(GOLD),
                                    )
                                    .on_hover_text(&tip);
                                    ui.label(
                                        RichText::new(usage::format_credits(t.free_value))
                                            .font(font_bold(12.0))
                                            .color(GREEN_LIGHT),
                                    )
                                    .on_hover_text(&tip);
                                    ui.label(
                                        RichText::new(format!("~{}", usage::format_usd(t.saved_usd())))
                                            .font(font_xbold(12.2))
                                            .color(GREEN),
                                    )
                                    .on_hover_text(&tip);
                                    ui.end_row();
                                }
                            });
                    });
            }
        });
        ui.add_space(14.0);

        // -------------------------------------------------- project breakdown
        let project_rows = report.project_rows();
        card(ui, |ui| {
            card_header(
                ui,
                Icon::Folder,
                BLUE,
                "Usage by Project",
                "Grouped by each transcript's working directory (cwd). Tokens and credits include all recorded calls.",
            );
            ui.add_space(6.0);
            if project_rows.is_empty() {
                empty_state(
                    ui,
                    Icon::Folder,
                    BLUE,
                    "No project usage recorded",
                    "Once transcripts contain a cwd or project folder, each project appears here.",
                );
            } else {
                egui::ScrollArea::horizontal()
                    .id_salt("projects_hscroll")
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        egui::Grid::new("wb_project_grid")
                            .num_columns(5)
                            .spacing([26.0, 7.0])
                            .striped(true)
                            .show(ui, |ui| {
                                for h in ["Project", "Calls", "Tokens", "Credits", "Saved"] {
                                    ui.label(RichText::new(h).font(font_xbold(10.5)).color(MUTED));
                                }
                                ui.end_row();
                                for row in &project_rows {
                                    let t = &row.totals;
                                    let tip = format!(
                                        "{}\nTokens: {} ({} new, {} cached, {} output)\nPaid credits: {}\nEstimated free value: {}\nTotal credits: {}\nSaved: ~{}",
                                        row.project,
                                        t.total_tokens(),
                                        t.uncached_tokens,
                                        t.cached_tokens,
                                        t.output_tokens,
                                        usage::format_credits(t.credits_used),
                                        usage::format_credits(t.free_value),
                                        usage::format_credits(t.total_credits()),
                                        usage::format_usd(t.saved_usd())
                                    );
                                    ui.label(
                                        RichText::new(&row.label)
                                            .font(font_bold(12.2))
                                            .color(TEXT),
                                    )
                                    .on_hover_text(&tip);
                                    ui.label(
                                        RichText::new(format!("{}  ({} paid / {} free)", t.calls, t.paid_calls, t.free_calls))
                                            .font(font_regular(12.0))
                                            .color(TEXT_SOFT),
                                    )
                                    .on_hover_text(&tip);
                                    ui.label(
                                        RichText::new(usage::format_tokens(t.total_tokens()))
                                            .font(font_mono(11.5))
                                            .color(TEXT),
                                    )
                                    .on_hover_text(&tip);
                                    ui.label(
                                        RichText::new(format!(
                                            "{}  (paid {} + free {})",
                                            usage::format_credits(t.total_credits()),
                                            usage::format_credits(t.credits_used),
                                            usage::format_credits(t.free_value)
                                        ))
                                        .font(font_bold(12.0))
                                        .color(GOLD),
                                    )
                                    .on_hover_text(&tip);
                                    ui.label(
                                        RichText::new(format!("~{}", usage::format_usd(t.saved_usd())))
                                            .font(font_xbold(12.2))
                                            .color(GREEN),
                                    )
                                    .on_hover_text(&tip);
                                    ui.end_row();
                                }
                            });
                    });
            }
        });
        ui.add_space(14.0);

        // ------------------------------------------------------------ recent days
        card(ui, |ui| {
            card_header(
                ui,
                Icon::Clock,
                BLUE,
                "Recent Days",
                "Last 14 calendar days (today and the 13 days before it) with recorded activity.",
            );
            ui.add_space(6.0);
            let start = today - CDuration::days(13);
            let mut days: Vec<(NaiveDate, usage::UsageTotals)> = report
                .days
                .iter()
                .filter_map(|(key, totals)| {
                    NaiveDate::parse_from_str(key, "%Y-%m-%d")
                        .ok()
                        .map(|date| (date, totals.clone()))
                })
                .filter(|(date, _)| *date >= start && *date <= today)
                .collect();
            days.sort_by(|a, b| b.0.cmp(&a.0));
            days.truncate(14);
            if days.is_empty() {
                empty_state(
                    ui,
                    Icon::Clock,
                    BLUE,
                    "No daily usage in the last 14 days",
                    "The model table and lifetime cards still reflect any older transcripts that were found.",
                );
            } else {
                egui::ScrollArea::horizontal()
                    .id_salt("days_hscroll")
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        egui::Grid::new("wb_days_grid")
                            .num_columns(5)
                            .spacing([26.0, 7.0])
                            .striped(true)
                            .show(ui, |ui| {
                                for h in ["Date", "Calls", "Tokens", "Credits", "Saved"] {
                                    ui.label(RichText::new(h).font(font_xbold(10.5)).color(MUTED));
                                }
                                ui.end_row();
                                for (date, t) in &days {
                                    let tip = format!(
                                        "{}\nPaid credits: {}\nEstimated free value: {}\nTokens: {} ({} new, {} cached, {} output)\nCalls: {}",
                                        date.format("%Y-%m-%d"),
                                        usage::format_credits(t.credits_used),
                                        usage::format_credits(t.free_value),
                                        t.total_tokens(),
                                        t.uncached_tokens,
                                        t.cached_tokens,
                                        t.output_tokens,
                                        t.calls
                                    );
                                    ui.label(
                                        RichText::new(date.format("%Y-%m-%d").to_string())
                                            .font(font_mono(11.8))
                                            .color(TEXT),
                                    )
                                    .on_hover_text(&tip);
                                    ui.label(
                                        RichText::new(t.calls.to_string())
                                            .font(font_bold(12.0))
                                            .color(TEXT),
                                    )
                                    .on_hover_text(&tip);
                                    ui.label(
                                        RichText::new(usage::format_tokens(t.total_tokens()))
                                            .font(font_mono(11.5))
                                            .color(TEXT_SOFT),
                                    )
                                    .on_hover_text(&tip);
                                    ui.label(
                                        RichText::new(format!(
                                            "{}  (paid {} + free {})",
                                            usage::format_credits(t.total_credits()),
                                            usage::format_credits(t.credits_used),
                                            usage::format_credits(t.free_value)
                                        ))
                                        .font(font_bold(12.0))
                                        .color(GOLD),
                                    )
                                    .on_hover_text(&tip);
                                    ui.label(
                                        RichText::new(format!("~{}", usage::format_usd(t.saved_usd())))
                                            .font(font_xbold(12.2))
                                            .color(GREEN),
                                    )
                                    .on_hover_text(&tip);
                                    ui.end_row();
                                }
                            });
                    });
            }
        });
        ui.add_space(12.0);
        ui.add(
            egui::Label::new(
                RichText::new(format!(
                    "Estimates only: free calls are valued at {} input / {} cached / {} output credits per 1M tokens (fitted DeepSeek-V4.1-Flash rates). $1 is shown as {} credits. Token speed comes from the last {} days of local client logs (output tokens / duration). Transcripts and logs are read-only; copied sessions are counted once; actual billing may differ.",
                    usage::RATE_INPUT_PER_MILLION,
                    usage::RATE_CACHED_PER_MILLION,
                    usage::RATE_OUTPUT_PER_MILLION,
                    usage::CREDITS_PER_USD,
                    usage::LOG_SCAN_DAYS
                ))
                .font(font_regular(11.0))
                .color(MUTED),
            )
            .wrap(),
        );
    }
}
