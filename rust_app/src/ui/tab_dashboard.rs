//! Usage Dashboard tab: approximate credits, savings, activity heatmap, model
//! and recent-day breakdowns.

use super::*;
use chrono::{Duration as CDuration, TimeZone};
use eframe::egui::{Align, CornerRadius, Layout, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use std::collections::BTreeMap;

fn total_credits(totals: &usage::UsageTotals) -> f64 {
    totals.total_credits()
}

fn clock_time(ms: f64) -> String {
    if !ms.is_finite() || ms <= 0.0 {
        return "-".to_string();
    }
    Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .map(|dt| dt.format("%H:%M:%S").to_string())
        .unwrap_or_else(|| "-".to_string())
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

/// Compact stat tile used inside the cross-device usage card (no outer card
/// surface of its own, so it nests cleanly inside `card`).
fn scope_stat(ui: &mut Ui, width: f32, label: &str, totals: &usage::UsageTotals, accent: Color32) {
    const HEIGHT: f32 = 132.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, HEIGHT), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter();
    let radius = CornerRadius::same(RADIUS_LG);
    painter.rect_filled(rect, radius, CARD_HI);
    let hovered = resp.hovered();
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(
            1.0,
            if hovered { mix(CARD_HI, accent, 0.6) } else { NORI_BORDER_SUBTLE },
        ),
        StrokeKind::Inside,
    );
    let left = rect.left() + 14.0;
    painter.text(
        Pos2::new(left, rect.top() + 12.0),
        egui::Align2::LEFT_TOP,
        label,
        font_bold(11.0),
        MUTED,
    );
    painter.text(
        Pos2::new(left, rect.top() + 30.0),
        egui::Align2::LEFT_TOP,
        format!("~{} cr", usage::format_credits(total_credits(totals))),
        font_bold(21.0),
        NORI_TEXT_STRONG,
    );
    painter.text(
        Pos2::new(left, rect.top() + 58.0),
        egui::Align2::LEFT_TOP,
        format!("approx. {}", usage::format_usd(totals.total_usd())),
        font_regular(11.0),
        GOLD,
    );
    painter.hline(
        rect.left() + 14.0..=rect.right() - 14.0,
        rect.top() + 80.0,
        Stroke::new(1.0, NORI_BORDER_SUBTLE),
    );
    painter.text(
        Pos2::new(left, rect.top() + 86.0),
        egui::Align2::LEFT_TOP,
        format!(
            "Paid {} · Free est. {}",
            usage::format_credits(totals.credits_used),
            usage::format_credits(totals.free_value)
        ),
        font_regular(10.5),
        MUTED,
    );
    painter.text(
        Pos2::new(left, rect.top() + 101.0),
        egui::Align2::LEFT_TOP,
        format!(
            "{} calls · {} tokens",
            totals.calls,
            usage::format_tokens(totals.total_tokens())
        ),
        font_regular(10.5),
        TEXT_SOFT,
    );
    painter.text(
        Pos2::new(left, rect.top() + 115.0),
        egui::Align2::LEFT_TOP,
        format!("Saved ~{}", usage::format_usd(totals.saved_usd())),
        font_bold(10.5),
        GREEN_LIGHT,
    );
    resp.on_hover_text(format!(
        "{label}\nApproximate value: {} credits ({})\nPaid credits: {}\nFree estimate: {} credits\nCalls: {}\nTokens: {}\nSaved: ~{}",
        usage::format_credits(total_credits(totals)),
        usage::format_usd(totals.total_usd()),
        usage::format_credits(totals.credits_used),
        usage::format_credits(totals.free_value),
        totals.calls,
        usage::format_tokens(totals.total_tokens()),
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

impl QuestApp {
    pub(super) fn dashboard_tab(&mut self, ui: &mut Ui) {
        // Live token-speed readout: cheap tail read of the newest client log,
        // refreshed every two seconds while the dashboard is visible.
        if self.last_live_refresh.elapsed() >= Duration::from_secs(2) {
            self.last_live_refresh = Instant::now();
            self.live_speed = usage::live_speed(None, usage::unix_now_ms());
        }
        ui.ctx().request_repaint_after(Duration::from_millis(1000));
        // Keep the shared usage totals fresh while the dashboard stays open.
        if self.last_usage_sync.elapsed() >= Duration::from_secs(300)
            && self.quota_sync.usage_sync
            && self.usage.is_some()
        {
            self.refresh_usage_sync(false);
        }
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

        // ------------------------------------------- cross-device usage card
        {
            let local_machine = usage_sync::machine_name();
            let others = usage_sync::other_machines(&self.usage_sync_doc, &local_machine);
            let laptop = others.first().cloned();
            let sync_busy = self.is_busy("usage_sync");
            let usage_sync_enabled = self.quota_sync.usage_sync;
            let gist_id = self.quota_sync.gist_id.clone();
            let last_usage_sync_ms = self.quota_sync.last_usage_sync_ms;
            let usage_sync_error = self.usage_sync_error.clone();
            let mut scope = self.usage_scope.min(2);
            let mut scope_changed = false;
            let mut sync_clicked = false;
            let mut toggle_clicked = false;

            card(ui, |ui| {
                card_header_row(
                    ui,
                    Icon::Link,
                    BLUE,
                    "PC + Laptop Usage",
                    "Credit usage from every device sharing your private GitHub Gist. Each device publishes only its daily totals; transcripts and prompts stay local.",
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
                            sync_clicked = true;
                        }
                        if let Some(index) = segmented(
                            ui,
                            "usage_scope",
                            &[
                                ("This PC", scope == 0),
                                ("Laptop", scope == 1),
                                ("Combined", scope == 2),
                            ],
                            false,
                        ) {
                            if index != scope {
                                scope = index;
                                scope_changed = true;
                            }
                        }
                    },
                );
                ui.add_space(8.0);

                if scope == 1 {
                    if let Some(device) = &laptop {
                        ui.horizontal_wrapped(|ui| {
                            let _ = pill_icon(
                                ui,
                                Icon::Check,
                                &format!("Laptop · {}", device.machine),
                                BLUE,
                            );
                            if device.updated_at > 0.0 {
                                let _ = pill(
                                    ui,
                                    &format!("Synced {}", clock_time(device.updated_at)),
                                    MUTED,
                                );
                            }
                            if others.len() > 1 {
                                let _ = pill(
                                    ui,
                                    &format!("+{} more device(s) in Combined", others.len() - 1),
                                    MUTED,
                                );
                            }
                        });
                        ui.add_space(6.0);
                    }
                } else if scope == 2 {
                    ui.horizontal_wrapped(|ui| {
                        let _ = pill_icon(
                            ui,
                            Icon::Dashboard,
                            &format!("This PC · {local_machine}"),
                            GREEN_LIGHT,
                        );
                        if let Some(device) = &laptop {
                            let _ = pill_icon(
                                ui,
                                Icon::Link,
                                &format!("Laptop · {}", device.machine),
                                BLUE,
                            );
                            if others.len() > 1 {
                                let _ = pill(ui, &format!("+{} more device(s)", others.len() - 1), MUTED);
                            }
                        } else {
                            let _ = pill(ui, "No other device synced yet", ORANGE);
                        }
                    });
                    ui.add_space(6.0);
                }

                let scope_periods: Option<BTreeMap<String, usage::UsageTotals>> = match scope {
                    1 => laptop.as_ref().map(|device| device.period_totals(today)),
                    2 => {
                        let combined = usage_sync::combine_days(
                            std::iter::once(&report.days)
                                .chain(others.iter().map(|device| &device.days)),
                        );
                        Some(usage::period_totals_for_days(&combined, today))
                    }
                    _ => Some(periods.clone()),
                };
                if let Some(scope_periods) = &scope_periods {
                    let labels = [
                        ("today", "Today", GREEN),
                        ("week", "Last 7 days", GREEN_LIGHT),
                        ("month", "Last 30 days", BLUE),
                        ("lifetime", "Lifetime", GOLD),
                    ];
                    let spacing = ui.spacing().item_spacing.x;
                    let avail = ui.available_width();
                    let tile_w = ((avail - spacing * 3.0) / 4.0).max(150.0);
                    ui.horizontal_wrapped(|ui| {
                        for (key, label, accent) in labels {
                            if let Some(totals) = scope_periods.get(key) {
                                scope_stat(ui, tile_w, label, totals, accent);
                            }
                        }
                    });
                } else {
                    empty_state(
                        ui,
                        Icon::Link,
                        BLUE,
                        "No other device has synced usage yet",
                        "Open WorkBuddy Quest on your laptop with the same GitHub Gist connected, then click Sync now. Its usage shows up in this tab and in Combined.",
                    );
                }

                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if gist_id.trim().is_empty() {
                        let _ = pill(ui, "Gist not connected yet", MUTED);
                    } else {
                        let _ = pill_icon(ui, Icon::Check, "Gist connected", GREEN_LIGHT)
                            .on_hover_text(format!("gist {gist_id}"));
                    }
                    if last_usage_sync_ms > 0.0 {
                        ui.label(
                            RichText::new(format!(
                                "Last usage sync: {}",
                                clock_time(last_usage_sync_ms)
                            ))
                            .font(font_regular(11.3))
                            .color(TEXT_SOFT),
                        );
                    }
                    if !usage_sync_error.trim().is_empty() {
                        let _ = pill_icon(ui, Icon::Warning, "Sync error", DANGER);
                        ui.label(
                            RichText::new(truncate(&usage_sync_error, 90))
                                .font(font_regular(11.3))
                                .color(NORI_DANGER_TEXT),
                        )
                        .on_hover_text(&usage_sync_error);
                    }
                });
                ui.add_space(4.0);
                let mut enabled = usage_sync_enabled;
                if check_row(ui, &mut enabled, "Share usage totals through GitHub Gist") {
                    toggle_clicked = true;
                }
            });

            if scope_changed {
                self.usage_scope = scope;
            }
            if toggle_clicked {
                self.quota_sync.usage_sync = !self.quota_sync.usage_sync;
                self.save_quota_sync_settings();
                if self.quota_sync.usage_sync {
                    self.refresh_usage_sync(true);
                }
            }
            if sync_clicked {
                self.refresh_usage_sync(true);
            }
        }
        ui.add_space(14.0);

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

        // ------------------------------------------------------- savings callout
        callout_frame(GOLD).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let _ = pill(ui, "Savings", GOLD);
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
