//! Foreground modal dialogs: quick switch, free quotas, account quota details,
//! check-in summary, guide, about and the post-operation restart prompt.

use super::*;
use eframe::egui::{Align, Layout};

fn field_label(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .font(font_bold(11.0))
            .color(MUTED),
    );
}

fn muted_text(ui: &mut Ui, text: &str) {
    ui.add(
        egui::Label::new(
            RichText::new(text)
                .font(font_regular(12.0))
                .color(MUTED),
        )
        .wrap(),
    );
}

fn model_status(q: &quota::ModelQuota) -> (String, Color32) {
    let text = if q.is_capped {
        if q.status_str.trim().is_empty() {
            "Capped".to_string()
        } else {
            q.status_str.clone()
        }
    } else if q.status == "exhausted" {
        "Exhausted".to_string()
    } else if q.status_str.trim().is_empty() {
        "Available".to_string()
    } else {
        q.status_str.clone()
    };
    let color = if q.is_capped || q.status == "exhausted" {
        DANGER
    } else if q.status == "available" || q.status_str.eq_ignore_ascii_case("available") {
        GREEN_LIGHT
    } else {
        GOLD
    };
    (text, color)
}

fn quota_reset_text(info: &quota::AccountQuota) -> String {
    let combine = |friendly: &str, dt: Option<&String>| -> String {
        match dt.filter(|s| !s.trim().is_empty()) {
            Some(dt) => format!("{friendly} ({dt})"),
            None => friendly.to_string(),
        }
    };
    if let Some(friendly) = info
        .reset_friendly
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        return combine(friendly, info.reset_dt_str.as_ref());
    }
    for key in [
        "hy4-flash",
        "deepseek-v4.1-flash",
        "glm-5.3-flash",
        "gemini-3.5-flash",
        "hy4-flash-free",
    ] {
        if let Some(model) = info.models.get(key) {
            if let Some(friendly) = model
                .reset_friendly
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                return combine(friendly, model.reset_dt_str.as_ref());
            }
        }
    }
    "Full daily quota / Ready".to_string()
}

fn model_for<'a>(
    info: &'a quota::AccountQuota,
    keys: &[&str],
) -> Option<&'a quota::ModelQuota> {
    keys.iter().find_map(|key| info.models.get(*key))
}

pub(super) fn draw_modals(app: &mut QuestApp, ctx: &egui::Context) {
    if app.restart_prompt.is_some() {
        restart_prompt_modal(app, ctx);
    } else if app.quota_detail_uid.is_some() {
        quota_detail_modal(app, ctx);
    } else if app.quotas_open {
        quotas_modal(app, ctx);
    } else if app.quick_switch_open {
        quick_switch_modal(app, ctx);
    } else if app.checkin_open {
        checkin_summary_modal(app, ctx);
    } else if app.guide_open {
        guide_modal(app, ctx);
    } else if app.about_open {
        about_modal(app, ctx);
    } else if app.settings_open {
        settings_modal(app, ctx);
    }
}

// ---------------------------------------------------------------------------
// Quick switch account
// ---------------------------------------------------------------------------

fn quick_switch_modal(app: &mut QuestApp, ctx: &egui::Context) {
    let backdrop = modal_backdrop(ctx);
    let mut close = backdrop;
    let mut switch_uid: Option<String> = None;

    modal_area(ctx, "wb_modal_quick_switch", 580.0, |ui| {
        modal_header(
            ui,
            Icon::Key,
            BLUE,
            "Quick Switch Account",
            "Pick a saved login for the active edition. WorkBuddy closes, the saved credentials become active and the client launches again.",
        );

        let current_uid = app
            .diag
            .as_ref()
            .map(|d| d.client_login_uid.clone())
            .unwrap_or_default();
        let current_email = app
            .diag
            .as_ref()
            .map(|d| d.client_nickname.clone())
            .unwrap_or_default();

        let _ = text_input(
            ui,
            &mut app.quick_switch_query,
            "Filter by email, account id or UIN",
            506.0,
        );
        ui.add_space(4.0);

        let query = app.quick_switch_query.trim().to_lowercase();
        let filtered: Vec<SavedAccount> = app
            .quick_switch_accounts
            .iter()
            .filter(|a| {
                query.is_empty()
                    || a.email.to_lowercase().contains(&query)
                    || a.uid.to_lowercase().contains(&query)
                    || a.uin.to_lowercase().contains(&query)
            })
            .cloned()
            .collect();

        if app.quick_switch_accounts.is_empty() {
            callout_frame(GOLD).show(ui, |ui| {
                muted_text(
                    ui,
                    "No saved login credentials were found for this edition. Log into an account in WorkBuddy once so its credentials are saved.",
                );
            });
        } else if filtered.is_empty() {
            muted_text(ui, "No saved account matches that filter.");
        } else {
            inset_frame().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .id_salt("quick_switch_scroll")
                    .max_height(286.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for acc in &filtered {
                            let selected =
                                app.quick_switch_selected.as_deref() == Some(acc.uid.as_str());
                            let is_current = !current_uid.is_empty() && acc.uid == current_uid;
                            let name = if acc.email.is_empty() {
                                acc.uid.clone()
                            } else {
                                acc.email.clone()
                            };
                            let mut label = format!("{}  ({})", name, short_id(&acc.uid));
                            if is_current {
                                label.push_str("  -- current login");
                            }
                            let resp = row_button(
                                ui,
                                selected,
                                &label,
                                ui.available_width(),
                                font_bold(12.5),
                            );
                            if resp.clicked() {
                                app.quick_switch_selected = Some(acc.uid.clone());
                            }
                            let _ = resp.on_hover_text(format!(
                                "Account ID: {}\nUIN: {}\nSaved credentials: {}",
                                acc.uid,
                                if acc.uin.is_empty() { "-" } else { &acc.uin },
                                acc.file
                            ));
                        }
                    });
            });
        }
        ui.add_space(8.0);

        let selected_is_current = app
            .quick_switch_selected
            .as_deref()
            .map(|uid| !current_uid.is_empty() && uid == current_uid)
            .unwrap_or(false);
        if selected_is_current {
            muted_text(
                ui,
                "That account is already the active WorkBuddy login. Pick another saved account to switch.",
            );
            ui.add_space(4.0);
        }
        let can_switch = app.quick_switch_selected.is_some()
            && !selected_is_current
            && !app.is_busy("switch");

        ui.horizontal(|ui| {
            let label = if app.is_busy("switch") {
                "Switching..."
            } else {
                "Switch Account"
            };
            if btn_icon(ui, Icon::Key, label, ButtonKind::Primary, can_switch).clicked() {
                if let Some(uid) = app.quick_switch_selected.clone() {
                    switch_uid = Some(uid);
                    close = true;
                }
            }
            if btn(ui, "Close", ButtonKind::Secondary, true).clicked() {
                close = true;
            }
        });
        ui.add_space(2.0);
        let current_text = if current_uid.is_empty() {
            "Current login: not detected.".to_string()
        } else {
            format!(
                "Current login: {} ({})",
                if current_email.is_empty() {
                    short_id(&current_uid)
                } else {
                    current_email
                },
                short_id(&current_uid)
            )
        };
        ui.label(
            RichText::new(current_text)
                .font(font_regular(11.5))
                .color(MUTED),
        );
    });

    if close {
        app.quick_switch_open = false;
    }
    if let Some(uid) = switch_uid {
        app.quick_switch_open = false;
        app.switch_active_account(&uid);
    }
}

// ---------------------------------------------------------------------------
// Free quotas across every account
// ---------------------------------------------------------------------------

fn quotas_modal(app: &mut QuestApp, ctx: &egui::Context) {
    let backdrop = modal_backdrop(ctx);
    let mut close = backdrop;
    let mut detail_uid: Option<String> = None;
    let mut refresh = false;

    modal_area(ctx, "wb_modal_quotas", 730.0, |ui| {
        modal_header(
            ui,
            Icon::Shield,
            GOLD,
            "Free Model Quotas",
            "Daily free-model quota for every account discovered in the active edition.",
        );

        let diag = app.diag.clone();
        if let Some(diag) = diag {
            if diag.accounts.is_empty() {
                empty_state(
                    ui,
                    Icon::Database,
                    GOLD,
                    "No accounts discovered",
                    "Open WorkBuddy at least once in this edition, then refresh diagnostics.",
                );
            } else {
                inset_frame().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    egui::ScrollArea::both()
                        .id_salt("quotas_modal_scroll")
                        .max_height(340.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            egui::Grid::new("quotas_modal_grid")
                                .num_columns(5)
                                .spacing([16.0, 9.0])
                                .striped(true)
                                .show(ui, |ui| {
                                    for header in [
                                        "Gmail / Account",
                                        "HY4-Flash",
                                        "GLM-5.3-Flash",
                                        "Gemini-3.5-Flash",
                                        "Details / Reset Time",
                                    ] {
                                        field_label(ui, header);
                                    }
                                    ui.end_row();

                                    for acc in &diag.accounts {
                                        let info = &acc.quota_info;
                                        let name = if acc.email.is_empty() {
                                            acc.user_id.clone()
                                        } else {
                                            acc.email.clone()
                                        };
                                        ui.vertical(|ui| {
                                            ui.spacing_mut().item_spacing.y = 1.0;
                                            ui.label(
                                                RichText::new(truncate(&name, 30))
                                                    .font(font_bold(12.0))
                                                    .color(if acc.is_current { GREEN_LIGHT } else { TEXT }),
                                            );
                                            ui.label(
                                                RichText::new(short_id(&acc.user_id))
                                                    .font(font_mono(10.5))
                                                    .color(MUTED),
                                            );
                                        });
                                        let hy = model_for(info, &["hy4-flash", "hy4-flash-free"]);
                                        let glm = model_for(info, &["glm-5.3-flash"]);
                                        let gem = model_for(info, &["gemini-3.5-flash"]);
                                        for model in [hy, glm, gem] {
                                            match model {
                                                Some(m) => {
                                                    let (text, color) = model_status(m);
                                                    ui.label(
                                                        RichText::new(truncate(&text, 22))
                                                            .font(font_bold(12.0))
                                                            .color(color),
                                                    )
                                                    .on_hover_text(format!(
                                                        "{}{}",
                                                        text,
                                                        m.reset_friendly
                                                            .as_ref()
                                                            .map(|r| format!("\nResets: {r}"))
                                                            .unwrap_or_default()
                                                    ));
                                                }
                                                None => {
                                                    ui.label(
                                                        RichText::new("-")
                                                            .font(font_bold(12.0))
                                                            .color(MUTED),
                                                    );
                                                }
                                            }
                                        }
                                        ui.vertical(|ui| {
                                            ui.spacing_mut().item_spacing.y = 2.0;
                                            ui.label(
                                                RichText::new(truncate(&quota_reset_text(info), 38))
                                                    .font(font_regular(11.0))
                                                    .color(MUTED),
                                            );
                                            let mut clicked = false;
                                            let resp = ui.add(
                                                egui::Button::new(
                                                    RichText::new("Details")
                                                        .font(font_bold(11.0))
                                                        .color(TEXT),
                                                )
                                                .fill(CARD_HI)
                                                .stroke(egui::Stroke::new(1.0, BORDER))
                                                .corner_radius(egui::CornerRadius::same(RADIUS_MD)),
                                            );
                                            if resp.clicked() {
                                                clicked = true;
                                            }
                                            if clicked {
                                                detail_uid = Some(acc.user_id.clone());
                                            }
                                        });
                                        ui.end_row();
                                    }
                                });
                        });
                });
            }
        } else {
            callout_frame(BLUE).show(ui, |ui| {
                muted_text(ui, "Loading account diagnostics...");
            });
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let busy = app.is_busy("diag");
            if btn_small_icon(
                ui,
                Icon::Refresh,
                if busy { "Refreshing..." } else { "Refresh Quotas" },
                ButtonKind::Secondary,
                !busy,
            )
            .clicked()
            {
                refresh = true;
            }
            if btn(ui, "Close", ButtonKind::Primary, true).clicked() {
                close = true;
            }
        });
    });

    if refresh {
        app.refresh_diagnostics();
    }
    if let Some(uid) = detail_uid {
        app.quotas_open = false;
        app.open_quota_detail(&uid);
    } else if close {
        app.quotas_open = false;
    }
}

// ---------------------------------------------------------------------------
// Per-account quota detail
// ---------------------------------------------------------------------------

fn quota_detail_modal(app: &mut QuestApp, ctx: &egui::Context) {
    let backdrop = modal_backdrop(ctx);
    let mut close = backdrop;
    let mut switch_uid: Option<String> = None;
    let uid = app.quota_detail_uid.clone().unwrap_or_default();

    let diag = app.diag.clone();
    let current_uid = diag
        .as_ref()
        .map(|d| d.client_login_uid.clone())
        .unwrap_or_default();
    let saved = diag
        .as_ref()
        .map(|d| d.saved_accounts.iter().any(|s| s.uid == uid))
        .unwrap_or(false);
    let account = diag
        .as_ref()
        .and_then(|d| d.accounts.iter().find(|a| a.user_id == uid).cloned());
    let email = account
        .as_ref()
        .map(|a| {
            if a.email.is_empty() {
                a.user_id.clone()
            } else {
                a.email.clone()
            }
        })
        .unwrap_or_else(|| short_id(&uid));
    let is_current = !current_uid.is_empty() && uid == current_uid;

    modal_area(ctx, "wb_modal_quota_detail", 680.0, |ui| {
        modal_header(
            ui,
            Icon::Shield,
            GOLD,
            "Account Quota Details",
            &format!("{email}  ·  Account ID {uid}"),
        );

        if let Some(acc) = &account {
            let info = &acc.quota_info;
            ui.horizontal_wrapped(|ui| {
                if acc.is_current {
                    let _ = pill_solid(ui, "Current login", GREEN);
                } else if saved {
                    let _ = pill(ui, "Switchable", BLUE);
                } else {
                    let _ = pill(ui, "No saved login", MUTED);
                }
                let _ = pill(ui, if info.is_capped { "Quota limited" } else { "Quota available" }, if info.is_capped { DANGER } else { GREEN_LIGHT });
                let _ = pill(ui, &format!("HY4: {}", acc.hy4_quota_str), if acc.hy4_is_capped { DANGER } else { GREEN_LIGHT });
            });
            ui.add_space(6.0);

            inset_frame().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                egui::ScrollArea::both()
                    .id_salt("quota_detail_scroll")
                    .max_height(286.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        egui::Grid::new("quota_detail_grid")
                            .num_columns(4)
                            .spacing([18.0, 9.0])
                            .striped(true)
                            .show(ui, |ui| {
                                for header in [
                                    "Model Name",
                                    "Daily Quota Status",
                                    "Reset Time",
                                    "Cap Limit Code",
                                ] {
                                    field_label(ui, header);
                                }
                                ui.end_row();

                                if info.models.is_empty() {
                                    ui.label(
                                        RichText::new("No quota records")
                                            .font(font_bold(12.0))
                                            .color(MUTED),
                                    );
                                    ui.label(
                                        RichText::new("-")
                                            .font(font_bold(12.0))
                                            .color(MUTED),
                                    );
                                    ui.label(
                                        RichText::new("-")
                                            .font(font_regular(11.5))
                                            .color(MUTED),
                                    );
                                    ui.label(
                                        RichText::new("Normal (0)")
                                            .font(font_mono(11.0))
                                            .color(GREEN_LIGHT),
                                    );
                                    ui.end_row();
                                } else {
                                    for m in info.models.values() {
                                        {
                                            ui.label(
                                                RichText::new(&m.name)
                                                    .font(font_bold(12.0))
                                                    .color(TEXT),
                                            );
                                            let (text, color) = model_status(m);
                                            ui.label(
                                                RichText::new(&text)
                                                    .font(font_bold(12.0))
                                                    .color(color),
                                            );
                                            let reset = m
                                                .reset_friendly
                                                .clone()
                                                .or_else(|| m.reset_dt_str.clone())
                                                .unwrap_or_else(|| "-".to_string());
                                            ui.label(
                                                RichText::new(truncate(&reset, 28))
                                                    .font(font_regular(11.5))
                                                    .color(GOLD),
                                            );
                                            let code = if m.is_capped {
                                                "6004 (ModelRateLimitCap)"
                                            } else {
                                                "Normal (0)"
                                            };
                                            ui.label(
                                                RichText::new(code)
                                                    .font(font_mono(11.0))
                                                    .color(if m.is_capped { DANGER } else { GREEN_LIGHT }),
                                            )
                                            .on_hover_text(
                                                if m.evidence.is_empty() {
                                                    "No cap evidence recorded.".to_string()
                                                } else {
                                                    format!("Evidence: {}", m.evidence)
                                                },
                                            );
                                            ui.end_row();
                                        }
                                    }
                                }
                            });
                    });
            });
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!("Quota details: {}", quota_reset_text(info)))
                    .font(font_regular(11.5))
                    .color(MUTED),
            );
        } else {
            callout_frame(GOLD).show(ui, |ui| {
                muted_text(
                    ui,
                    "This account is not part of the current diagnostics snapshot. Refresh diagnostics or pick another account.",
                );
            });
        }
        ui.add_space(10.0);

        ui.horizontal(|ui| {
            let can_switch = !is_current && saved && !app.is_busy("switch");
            let label = if is_current {
                "Current Login"
            } else if app.is_busy("switch") {
                "Switching..."
            } else {
                "Switch To This Account"
            };
            if btn_icon(ui, Icon::Key, label, ButtonKind::Primary, can_switch).clicked() {
                switch_uid = Some(uid.clone());
                close = true;
            }
            if btn(ui, "Close", ButtonKind::Secondary, true).clicked() {
                close = true;
            }
            if !is_current && !saved {
                ui.label(
                    RichText::new("No saved credentials for this account.")
                        .font(font_regular(11.0))
                        .color(GOLD),
                );
            }
        });
    });

    if close {
        app.quota_detail_uid = None;
    }
    if let Some(target) = switch_uid {
        app.quota_detail_uid = None;
        app.switch_active_account(&target);
    }
}

// ---------------------------------------------------------------------------
// Check-in summary
// ---------------------------------------------------------------------------

fn checkin_account_row(ui: &mut Ui, c: &AccountCredit) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(truncate(&c.email, 34))
                .font(font_bold(12.0))
                .color(TEXT),
        );
        ui.label(
            RichText::new(short_id(&c.uid))
                .font(font_mono(10.5))
                .color(MUTED),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let (label, color) = checkin_state_info(c);
            let _ = pill(ui, &label, color);
        });
    });
    let mut parts: Vec<String> = Vec::new();
    if !c.checkin_credit.trim().is_empty() {
        parts.push(format!("Credit: +{}", c.checkin_credit.trim()));
    }
    if !c.checkin_message.trim().is_empty() {
        parts.push(c.checkin_message.trim().to_string());
    }
    if !c.balance_error.trim().is_empty() {
        parts.push(c.balance_error.trim().to_string());
    }
    if parts.is_empty() {
        parts.push("No extra message from the server.".to_string());
    }
    ui.add(
        egui::Label::new(
            RichText::new(parts.join("  ·  "))
                .font(font_regular(11.0))
                .color(MUTED),
        )
        .wrap(),
    );
}

fn checkin_summary_modal(app: &mut QuestApp, ctx: &egui::Context) {
    let backdrop = modal_backdrop(ctx);
    let mut close = backdrop;
    let mut recheck = false;
    let results = app.checkin_summary.clone().unwrap_or_default();

    modal_area(ctx, "wb_modal_checkin", 660.0, |ui| {
        modal_header(
            ui,
            Icon::Gem,
            GOLD,
            "Daily Check-in Summary",
            "Today's check-in state for every saved account in the active edition.",
        );

        if results.is_empty() {
            empty_state(
                ui,
                Icon::Gem,
                GOLD,
                "No check-in results yet",
                "Click Daily Check-in on the Router & Credits tab to claim today's credit for every saved account.",
            );
        } else {
            let claimed = results
                .iter()
                .filter(|c| matches!(c.checkin_state.as_str(), "claimed" | "claimed_delayed"))
                .count();
            let already = results
                .iter()
                .filter(|c| c.checkin_state == "already_checked_in")
                .count();
            let failed_rows: Vec<AccountCredit> = results
                .iter()
                .filter(|c| c.checkin_state == "failed")
                .cloned()
                .collect();
            let other_rows: Vec<AccountCredit> = results
                .iter()
                .filter(|c| c.checkin_state != "failed")
                .cloned()
                .collect();
            let other_count = results.len().saturating_sub(failed_rows.len());
            let accent = if failed_rows.is_empty() { GREEN } else { GOLD };
            callout_frame(accent).show(ui, |ui| {
                ui.label(
                    RichText::new(format!(
                        "{claimed} claimed  ·  {already} already checked in  ·  {other_count} account(s) shown  ·  {} failed",
                        failed_rows.len()
                    ))
                    .font(font_bold(12.0))
                    .color(TEXT),
                );
            });
            ui.add_space(8.0);

            if !other_rows.is_empty() {
                ui.label(
                    RichText::new("Account Results")
                        .font(font_xbold(13.0))
                        .color(TEXT),
                );
                ui.add_space(3.0);
                inset_frame().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .id_salt("checkin_summary_scroll")
                        .max_height(if failed_rows.is_empty() { 300.0 } else { 210.0 })
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for (index, c) in other_rows.iter().enumerate() {
                                if index > 0 {
                                    ui.add_space(4.0);
                                    ui.separator();
                                    ui.add_space(4.0);
                                }
                                checkin_account_row(ui, c);
                            }
                        });
                });
            }

            if !failed_rows.is_empty() {
                ui.add_space(8.0);
                ui.label(
                    RichText::new("Needs Attention")
                        .font(font_xbold(13.0))
                        .color(DANGER),
                );
                ui.add_space(3.0);
                egui::ScrollArea::vertical()
                    .id_salt("checkin_failure_scroll")
                    .max_height(140.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for c in &failed_rows {
                            callout_frame(DANGER).show(ui, |ui| {
                                checkin_account_row(ui, c);
                            });
                            ui.add_space(4.0);
                        }
                    });
            }
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let checkin_busy = app.is_busy("checkin") || app.is_busy("credits");
            if btn_small_icon(
                ui,
                Icon::Refresh,
                "Check In Again",
                ButtonKind::Secondary,
                !checkin_busy && !results.is_empty(),
            )
            .clicked()
            {
                recheck = true;
                close = true;
            }
            if btn(ui, "Close", ButtonKind::Primary, true).clicked() {
                close = true;
            }
        });
    });

    if close {
        app.checkin_open = false;
    }
    if recheck {
        app.refresh_credits(true);
    }
}

// ---------------------------------------------------------------------------
// Restart prompt after merge / repair / session migration / rollback
// ---------------------------------------------------------------------------

fn restart_prompt_modal(app: &mut QuestApp, ctx: &egui::Context) {
    let _ = modal_backdrop(ctx);
    let mut close = false;
    let mut restart = false;
    let message = app.restart_prompt.clone().unwrap_or_default();

    modal_area(ctx, "wb_modal_restart", 540.0, |ui| {
        modal_header(ui, Icon::Refresh, GREEN, "Restart WorkBuddy?", &message);
        callout_frame(GREEN).show(ui, |ui| {
            muted_text(
                ui,
                "Restarting applies the changes immediately. Choose Later if you want to inspect the results or open another backup first.",
            );
        });
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if btn_icon(ui, Icon::Refresh, "Restart WorkBuddy", ButtonKind::Primary, true).clicked()
            {
                restart = true;
                close = true;
            }
            if btn(ui, "Later", ButtonKind::Secondary, true).clicked() {
                close = true;
            }
        });
    });

    if close {
        app.restart_prompt = None;
    }
    if restart {
        app.restart_workbuddy();
    }
}

// ---------------------------------------------------------------------------
// Migration guide & troubleshooting
// ---------------------------------------------------------------------------

fn guide_section(ui: &mut Ui, title: &str, body: &str) {
    ui.label(
        RichText::new(title)
            .font(font_xbold(13.5))
            .color(TEXT),
    );
    ui.add_space(2.0);
    ui.add(
        egui::Label::new(
            RichText::new(body)
                .font(font_regular(12.0))
                .color(TEXT_SOFT),
        )
        .wrap(),
    );
    ui.add_space(8.0);
    ui.separator();
    ui.add_space(8.0);
}

fn guide_modal(app: &mut QuestApp, ctx: &egui::Context) {
    let backdrop = modal_backdrop(ctx);
    let mut close = backdrop;

    modal_area(ctx, "wb_modal_guide", 720.0, |ui| {
        modal_header(
            ui,
            Icon::Book,
            GREEN,
            "Migration Guide & Troubleshooting",
            "Short answers to the questions that come up most often while moving or routing accounts.",
        );

        egui::ScrollArea::vertical()
            .id_salt("guide_scroll")
            .max_height(410.0)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                guide_section(
                    ui,
                    "Why do my chats disappear after switching accounts?",
                    "WorkBuddy filters conversations by the logged-in user_id, so another account's chats look empty until they belong to that account. Nothing is deleted by a login switch. Use Full Account Merge to move sessions, groups, memory and connectors to the target account, and enable Reset EdgeSync cloud mapping so the target account pulls a fresh cloud mapping.",
                );
                guide_section(
                    ui,
                    "Why must WorkBuddy be closed before migrating?",
                    "The desktop client keeps the SQLite database open with WAL/SHM sidecar files. Writing a migration or rollback while it is running can hit locked files or produce an inconsistent database. Check the WorkBuddy Client card in the sidebar and use Close before merging, migrating, restoring or rolling back.",
                );
                guide_section(
                    ui,
                    "Which login UID is authoritative?",
                    "The primary.uid in storage/skeleton/account-snapshot.json is the login UID used for diagnostics. The Merge tab also reads the legacy storage JSON and daemon UID. When those values disagree the Diagnose card shows an Account Mismatch notice with the detected values so you can switch to a clean saved login or merge into the actual login.",
                );
                guide_section(
                    ui,
                    "What does resetting the EdgeSync cloud mapping do?",
                    "It removes the old cloud mapping metadata from the local database so the target account creates or fetches its own mapping on the next sync. This is recommended after a full account merge because a mapping left over from the source account can make synced chats appear under the wrong owner. The change is recorded in the automatic merge backup and can be undone from Backups & Rollback.",
                );
                guide_section(
                    ui,
                    "A migration or rollback failed — what now?",
                    "Open the Activity Log to read the exact error, make sure WorkBuddy is closed, and retry. Every account merge, session migration and router switch writes a safety backup first, so you can restore the previous state from Backups & Rollback. For session migrations, Precise rollback reverts only the files touched by that migration while Full rollback restores the whole database snapshot.",
                );
                guide_section(
                    ui,
                    "Where do backups live and how do I undo a change?",
                    "Backups & Rollback scans the migration backup folders of both editions (plus your custom directory when one is selected). Pick a backup row to inspect its tag, account flow, session and stored contents, then roll back. Backups are never deleted by a rollback, so you can move forward again after checking the result.",
                );
                guide_section(
                    ui,
                    "Why does a free model show as limited or capped?",
                    "Free quotas are read from local WorkBuddy cap files and rate-limit events in the client logs. Capped or exhausted models reset at the time shown in Free Quotas and Account Quota Details. If a model has no recorded data yet, use it once in WorkBuddy or refresh diagnostics so the local evidence is picked up.",
                );
                guide_section(
                    ui,
                    "How does the Auto Account Router hand off a conversation?",
                    "When the tracked free model reports a real HTTP 429 quota error (or remaining quota reaches the safety margin), the router activates the best saved account, can restart WorkBuddy, then reopens the interrupted conversation and optionally continues the task. Turn on Dry run first to see decisions without switching anything. Settings are shared with the Python tool.",
                );
                muted_text(
                    ui,
                    "Tip: press F5 to refresh all data, Ctrl+Q to exit and Esc to close any open dialog.",
                );
            });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if btn(ui, "Close", ButtonKind::Primary, true).clicked() {
                close = true;
            }
            muted_text(ui, "All operations stay on this machine.");
        });
    });

    if close {
        app.guide_open = false;
    }
}

// ---------------------------------------------------------------------------
// About
// ---------------------------------------------------------------------------

fn about_modal(app: &mut QuestApp, ctx: &egui::Context) {
    let backdrop = modal_backdrop(ctx);
    let mut close = backdrop;
    let mut copy_repo = false;
    let mut copy_release = false;
    let mut do_check = false;
    let mut do_install = false;
    let repo = "https://github.com/Astra123489/workbuddy-account-migrate";

    modal_area(ctx, "wb_modal_about", 660.0, |ui| {
        modal_header(
            ui,
            Icon::Logo,
            GREEN,
            "WorkBuddy Quest",
            "Native Rust desktop companion for WorkBuddy account management, migration and routing.",
        );

        callout_frame(GOLD).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let _ = pill_solid(
                    ui,
                    &format!("Version {}", crate::update::CURRENT_VERSION),
                    GOLD,
                );
                let _ = pill(ui, "Rust / egui", ORANGE);
                let _ = pill(ui, "Feature parity 1.6.4", BLUE);
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new("Matte dark Nori UI theme — no accounts in the cloud, no secrets in the log.")
                    .font(font_bold(12.0))
                    .color(TEXT_SOFT),
            );
        });
        ui.add_space(8.0);

        egui::ScrollArea::vertical()
            .id_salt("about_scroll")
            .max_height(330.0)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (icon, accent, title, body) in [
                    (
                        Icon::Dashboard,
                        GREEN,
                        "Usage Dashboard",
                        "Approximate credits, tokens, savings and a 53-week activity heatmap from local transcripts. Paid credits come from recorded values; free calls are estimated with fitted DeepSeek-V4.1-Flash rates at 117 credits = $1.",
                    ),
                    (
                        Icon::Merge,
                        GREEN_LIGHT,
                        "Full Account Merge",
                        "Moves sessions, groups, memory and connectors between accounts with a full safety backup, optional EdgeSync mapping reset and group repair. Account table shows login status, quotas, sessions and context menus.",
                    ),
                    (
                        Icon::Session,
                        PURPLE,
                        "Single Session Migration",
                        "Copy, move, clone or reassign one conversation across or within editions, with conflict detection, working-directory details and a dry-run pre-check.",
                    ),
                    (
                        Icon::Tasks,
                        GOLD,
                        "Tasks & Todos Recovery",
                        "Browses historical task and todo lists and restores them into the current or a chosen session, or exports TaskCreate commands to the clipboard.",
                    ),
                    (
                        Icon::Backups,
                        ORANGE,
                        "Backups & Rollback",
                        "Finds every account and session backup across both editions, shows what each one contains and rolls back precisely or fully.",
                    ),
                    (
                        Icon::Router,
                        BLUE,
                        "Auto Account Router & Daily Credits",
                        "Watches free-model quota, hands off interrupted chats, fetches balances and claims daily check-ins for every saved account.",
                    ),
                    (
                        Icon::Power,
                        GREEN,
                        "Client Controls & Quick Switch",
                        "Launch, restart or close WorkBuddy with inline confirmations, quick-switch saved logins and monitor the client from every tab.",
                    ),
                ] {
                    ui.horizontal(|ui| {
                        let _ = icon_tile(ui, icon, accent, 32.0);
                        ui.vertical(|ui| {
                            ui.set_max_width((ui.available_width() - 4.0).max(120.0));
                            ui.label(
                                RichText::new(title)
                                    .font(font_xbold(12.8))
                                    .color(TEXT),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(body)
                                        .font(font_regular(11.5))
                                        .color(MUTED),
                                )
                                .wrap(),
                            );
                        });
                    });
                    ui.add_space(6.0);
                }
                ui.separator();
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Updates")
                        .font(font_xbold(12.0))
                        .color(MUTED),
                );
                ui.horizontal_wrapped(|ui| {
                    let (status_color, status_icon) = if app.update_busy {
                        (GOLD, Icon::Refresh)
                    } else if app.update_info.is_some() {
                        (GOLD, Icon::Download)
                    } else {
                        (GREEN_LIGHT, Icon::Check)
                    };
                    let _ = pill_icon(ui, status_icon, &app.update_status, status_color);
                    if let Some(info) = &app.update_info {
                        let _ = pill(ui, &format!("Latest v{}", info.latest_version), GOLD);
                    }
                });
                if let Some(info) = app.update_info.clone() {
                    ui.add_space(3.0);
                    if !info.name.is_empty() && info.name != app.update_status {
                        ui.label(
                            RichText::new(&info.name)
                                .font(font_xbold(12.0))
                                .color(TEXT),
                        );
                    }
                    if !info.notes.trim().is_empty() {
                        ui.add(
                            egui::Label::new(
                                RichText::new(truncate(info.notes.trim(), 320))
                                    .font(font_regular(11.0))
                                    .color(MUTED),
                            )
                            .wrap(),
                        );
                    }
                    if let Some(asset) = &info.asset_name {
                        muted_text(ui, &format!("Release asset: {asset}"));
                    } else {
                        muted_text(
                            ui,
                            "This release has no downloadable Windows installer asset attached.",
                        );
                    }
                    if info.asset_name.is_some() && cfg!(not(windows)) {
                        muted_text(
                            ui,
                            "Automatic installation is only supported on Windows; copy the release link to download it.",
                        );
                    }
                }
                ui.add_space(5.0);
                ui.horizontal_wrapped(|ui| {
                    let check_enabled = !app.update_busy;
                    if btn_small_icon(
                        ui,
                        Icon::Refresh,
                        if app.update_busy { "Working..." } else { "Check for Updates" },
                        ButtonKind::Secondary,
                        check_enabled,
                    )
                    .clicked()
                    {
                        do_check = true;
                    }
                    let can_install = !app.update_busy
                        && app
                            .update_info
                            .as_ref()
                            .map(|i| i.asset_url.is_some())
                            .unwrap_or(false)
                        && cfg!(windows);
                    if btn_small_icon(
                        ui,
                        Icon::Download,
                        "Install Update",
                        ButtonKind::Primary,
                        can_install,
                    )
                    .clicked()
                    {
                        do_install = true;
                    }
                    if app.update_info.is_some()
                        && btn_small_icon(
                            ui,
                            Icon::Link,
                            "Copy Release Link",
                            ButtonKind::Secondary,
                            true,
                        )
                        .clicked()
                    {
                        copy_release = true;
                    }
                });
                ui.add_space(4.0);
                let ac = ui.checkbox(
                    &mut app.update_settings.auto_check,
                    "Check GitHub Releases for updates on startup",
                );
                let ai = ui.checkbox(
                    &mut app.update_settings.auto_install,
                    "Install updates automatically and restart",
                );
                if ac.changed() || ai.changed() {
                    app.update_settings.save();
                    app.push_log(format!(
                        "Update settings saved: auto-check {}, auto-install {}.",
                        if app.update_settings.auto_check { "on" } else { "off" },
                        if app.update_settings.auto_install { "on" } else { "off" }
                    ));
                }
                muted_text(
                    ui,
                    "Automatic updates read the latest public GitHub Release, verify its SHA-256 checksum when published, install the MSI and reopen the app.",
                );

                ui.separator();
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Repository")
                        .font(font_xbold(12.0))
                        .color(MUTED),
                );
                ui.label(
                    RichText::new(repo)
                        .font(font_mono(11.0))
                        .color(GREEN_LIGHT),
                );
                ui.label(
                    RichText::new("Bundled Nunito typeface by Vernon Adams and the Nunito Project Authors, licensed under the SIL Open Font License 1.1.")
                        .font(font_regular(11.0))
                        .color(MUTED),
                );
            });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if btn_small_icon(ui, Icon::Link, "Copy Repository Link", ButtonKind::Secondary, true)
                .clicked()
            {
                copy_repo = true;
            }
            if btn(ui, "Close", ButtonKind::Primary, true).clicked() {
                close = true;
            }
        });
    });

    if do_check {
        app.start_update_check(true);
    }
    if do_install {
        app.start_update_install();
    }
    if copy_release {
        if let Some(info) = &app.update_info {
            let link = if info.html_url.trim().is_empty() {
                repo.to_string()
            } else {
                info.html_url.clone()
            };
            ctx.copy_text(link);
            app.push_log("Release link copied to the clipboard.");
            app.push_toast(
                ToastKind::Info,
                "Release link copied",
                "Paste it into your browser to open the release page.");
        }
    }
    if copy_repo {
        ctx.copy_text(repo.to_string());
        app.push_log("Repository link copied to the clipboard.");
        app.push_toast(
            ToastKind::Info,
            "Repository link copied",
            "Paste it into your browser to open the project page.");
    }
    if close {
        app.about_open = false;
    }
}

// ---------------------------------------------------------------------------
// Visible pages (settings)
// ---------------------------------------------------------------------------

fn settings_modal(app: &mut QuestApp, ctx: &egui::Context) {
    let backdrop = modal_backdrop(ctx);
    let mut close = backdrop;
    let mut changed = false;
    let mut show_all = false;

    modal_area(ctx, "wb_modal_settings", 600.0, |ui| {
        modal_header(
            ui,
            Icon::Sliders,
            BLUE,
            "Visible Pages",
            "Choose which tools are shown in the sidebar. Hidden pages keep working and their data is untouched — turn them back on whenever you want.",
        );

        let visible = app.ui_settings.visible_count();
        let total = crate::ui_settings::TAB_KEYS.len();
        ui.horizontal(|ui| {
            let _ = pill(ui, &format!("{visible} of {total} pages shown"), BLUE);
            if visible < total {
                let _ = pill(ui, &format!("{} hidden", total - visible), MUTED);
            }
        });
        ui.add_space(4.0);

        egui::ScrollArea::vertical()
            .id_salt("settings_pages_scroll")
            .max_height(360.0)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                inset_frame().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    for tab in Tab::ALL {
                        let key = tab.key();
                        let mut shown = !app.ui_settings.is_hidden(key);
                        let is_last = shown && app.ui_settings.visible_count() <= 1;
                        ui.horizontal(|ui| {
                            let _ = icon_tile(ui, tab.icon(), tab.accent(), 26.0);
                            ui.vertical(|ui| {
                                ui.set_max_width((ui.available_width() - 4.0).max(120.0));
                                if is_last {
                                    let mut keep = true;
                                    let _ = check_row(ui, &mut keep, tab.long_label());
                                    muted_text(ui, "At least one page must stay visible.");
                                } else {
                                    if check_row(ui, &mut shown, tab.long_label())
                                        && app.ui_settings.set_hidden(key, !shown)
                                    {
                                        changed = true;
                                    }
                                    muted_text(ui, tab.description());
                                }
                            });
                        });
                        ui.add_space(2.0);
                    }
                });
            });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if btn_small_icon(
                ui,
                Icon::Refresh,
                "Show all pages",
                ButtonKind::Secondary,
                visible < total,
            )
            .clicked()
            {
                show_all = true;
            }
            if btn(ui, "Done", ButtonKind::Primary, true).clicked() {
                close = true;
            }
            muted_text(ui, "Saved automatically.");
        });
    });

    if show_all && app.ui_settings.show_all() {
        changed = true;
    }
    if changed {
        app.ui_settings.save();
        app.ensure_visible_tab();
        app.push_log(format!(
            "Visible pages updated: {} of {} pages shown.",
            app.ui_settings.visible_count(),
            crate::ui_settings::TAB_KEYS.len()
        ));
    }
    if close {
        app.settings_open = false;
    }
}
