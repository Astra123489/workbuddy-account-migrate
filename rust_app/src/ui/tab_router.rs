//! Auto Account Router & Credits tab: settings, live quota decision status,
//! account snapshots and daily credit check-in table.

use super::*;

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

impl QuestApp {
    pub(super) fn router_tab(&mut self, ui: &mut Ui) {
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
                    RichText::new("The monitor is running in the background. Settings changes are picked up on the next poll or after Save Settings.")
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

        // ----------------------------------------------------------- accounts
        let accounts = self.router_accounts.clone();
        let model_key = self.router_cfg.model.clone();
        card(ui, |ui| {
            card_header_row(
                ui,
                Icon::Shield,
                GREEN_LIGHT,
                "Saved Accounts & Quota",
                &format!(
                    "{} account(s) tracked for {}",
                    accounts.len(),
                    quota::display_name_for(
                        &model_key,
                        self.router_cfg.edition_value(),
                        self.router_cfg.custom_dir_opt()
                    )
                ),
                |ui| {
                    let _ = pill_icon(ui, Icon::Sparkle, "Free models", GREEN_LIGHT);
                },
            );
            ui.add_space(6.0);
            if accounts.is_empty() {
                empty_state(
                    ui,
                    Icon::Shield,
                    GREEN_LIGHT,
                    "No saved accounts or quota snapshots yet",
                    "Click Refresh Quota to read saved logins and their free-model quota state.",
                );
            } else {
                table_viewport(ui, "router_accounts_scroll", accounts.len(), 300.0, |ui| {
                        egui::Grid::new("wb_router_accounts_grid")
                            .num_columns(6)
                            .spacing([9.0, 7.0])
                            .striped(true)
                            .show(ui, |ui| {
                                for h in [
                                    "Account",
                                    "Active",
                                    "State",
                                    "Remaining",
                                    "Resets",
                                    "Evidence",
                                ] {
                                    ui.label(RichText::new(h).font(font_xbold(10.5)).color(MUTED));
                                }
                                ui.end_row();
                                for acc in &accounts {
                                    ui.label(
                                        RichText::new(truncate(
                                            &account_display_name(&acc.email, &acc.uid),
                                            31,
                                        ))
                                        .font(if acc.is_current {
                                            font_xbold(12.0)
                                        } else {
                                            font_bold(12.0)
                                        })
                                        .color(if acc.is_current { GREEN } else { TEXT }),
                                    )
                                    .on_hover_text(format!("{}\nAccount ID: {}", acc.email, acc.uid));
                                    if acc.is_current {
                                        let _ = pill_solid(ui, "Current", GREEN);
                                    } else {
                                        ui.label(RichText::new("-").color(MUTED).size(12.0));
                                    }
                                    match acc.model_state(&model_key) {
                                        Some(s) => {
                                            let (text, color) = if s.is_capped
                                                || s.status == "exhausted"
                                            {
                                                ("Exhausted".to_string(), DANGER)
                                            } else if s.remaining.is_some() {
                                                ("Available".to_string(), GREEN_LIGHT)
                                            } else if s.status_str.trim().is_empty() {
                                                ("Available".to_string(), GREEN_LIGHT)
                                            } else {
                                                (s.status_str.clone(), GREEN_LIGHT)
                                            };
                                            let _ = pill(ui, &text, color);
                                            ui.label(
                                                RichText::new(match s.remaining {
                                                    Some(n) => format!("{n} left"),
                                                    None => "-".to_string(),
                                                })
                                                .font(font_bold(12.0))
                                                .color(TEXT),
                                            );
                                            let reset_text = s
                                                .reset_friendly
                                                .clone()
                                                .or_else(|| s.reset_dt_str.clone())
                                                .unwrap_or_else(|| "-".to_string());
                                            ui.label(
                                                RichText::new(truncate(&reset_text, 22))
                                                    .font(font_regular(11.3))
                                                    .color(GOLD),
                                            )
                                            .on_hover_text(reset_text);
                                            ui.label(
                                                RichText::new(if s.evidence.is_empty() {
                                                    "-".to_string()
                                                } else {
                                                    truncate(&s.evidence, 22)
                                                })
                                                .font(font_mono(10.2))
                                                .color(MUTED),
                                            )
                                            .on_hover_text(s.evidence.clone());
                                        }
                                        None => {
                                            ui.label(
                                                RichText::new("No data")
                                                    .font(font_bold(12.0))
                                                    .color(MUTED),
                                            );
                                            for _ in 0..4 {
                                                ui.label(
                                                    RichText::new("-")
                                                        .font(font_regular(12.0))
                                                        .color(MUTED),
                                                );
                                            }
                                        }
                                    }
                                    ui.end_row();
                                }
                            });
                });
            }
        });
        ui.add_space(14.0);

        // ------------------------------------------------------------ credits
        let credits = self.credits.clone();
        let mut refresh_credits_clicked = false;
        let mut checkin_clicked = false;
        let checkin_busy = self.is_busy("checkin");
        let credits_busy = self.is_busy("credits");
        card(ui, |ui| {
            card_header_row(
                ui,
                Icon::Gem,
                GOLD,
                "Daily Credits & Check-in",
                "Balances come from the WorkBuddy billing API using saved credentials; daily check-in claims today's credit where available.",
                |ui| {
                    if btn_icon(
                        ui,
                        Icon::Gem,
                        if checkin_busy { "Checking in..." } else { "Daily Check-in" },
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
                        if credits_busy { "Refreshing..." } else { "Refresh Credits" },
                        ButtonKind::Secondary,
                        !credits_busy && !checkin_busy,
                    )
                    .clicked()
                    {
                        refresh_credits_clicked = true;
                    }
                },
            );
            ui.add_space(6.0);
            if credits.is_empty() {
                if self.credits_loaded {
                    empty_state(
                        ui,
                        Icon::Gem,
                        GOLD,
                        "No saved accounts for credit checks",
                        "Log into WorkBuddy at least once so a saved login exists for this edition.",
                    );
                } else {
                    empty_state(
                        ui,
                        Icon::Gem,
                        GOLD,
                        "No credit data loaded yet",
                        "Click Refresh Credits to fetch balances and check-in status for every saved account.",
                    );
                }
            } else {
                ui.horizontal_wrapped(|ui| {
                    let ok_count = credits.iter().filter(|c| c.balance_ok).count();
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
                    let _ = pill_icon(
                        ui,
                        Icon::Gem,
                        &format!("{ok_count}/{} balances loaded", credits.len()),
                        GOLD,
                    );
                    if claimed > 0 {
                        let _ = pill(ui, &format!("{claimed} claimed"), GREEN_LIGHT);
                    }
                    if already > 0 {
                        let _ = pill(ui, &format!("{already} already checked in"), BLUE);
                    }
                    if failed > 0 {
                        let _ = pill(ui, &format!("{failed} failed"), DANGER);
                    }
                    if self.checkin_summary.is_some() {
                        if btn_small(ui, "View Summary", ButtonKind::Secondary, true).clicked() {
                            self.close_all_other_modals(ModalKind::Checkin);
                            self.checkin_open = true;
                        }
                    }
                });
                ui.add_space(6.0);
                table_viewport(ui, "wb_credits_scroll", credits.len(), 290.0, |ui| {
                        egui::Grid::new("wb_credits_grid")
                            .num_columns(8)
                            .spacing([8.0, 7.0])
                            .striped(true)
                            .show(ui, |ui| {
                                for h in [
                                    "Account",
                                    "Balance",
                                    "Plan",
                                    "Checked in today",
                                    "Check-in state",
                                    "Streak",
                                    "Daily credit",
                                    "Detail",
                                ] {
                                    ui.label(RichText::new(h).font(font_xbold(10.5)).color(MUTED));
                                }
                                ui.end_row();
                                for c in &credits {
                                    ui.label(
                                        RichText::new(truncate(
                                            &account_display_name(&c.email, &c.uid),
                                            27,
                                        ))
                                        .font(font_bold(12.0))
                                        .color(TEXT),
                                    )
                                    .on_hover_text(format!("{}\nAccount ID: {}", c.email, c.uid));
                                    if c.balance_ok {
                                        ui.label(
                                            RichText::new(format!("{} cr", c.balance))
                                                .font(font_xbold(12.0))
                                                .color(GOLD),
                                        )
                                        .on_hover_text(format!("{} credits", c.balance));
                                    } else {
                                        ui.label(
                                            RichText::new("unavailable")
                                                .font(font_bold(12.0))
                                                .color(DANGER),
                                        )
                                        .on_hover_text(if c.balance_error.is_empty() {
                                            "Balance could not be read.".to_string()
                                        } else {
                                            c.balance_error.clone()
                                        });
                                    }
                                    let plan = match c.is_paid {
                                        Some(true) => "Paid".to_string(),
                                        Some(false) => "Free".to_string(),
                                        None => "-".to_string(),
                                    };
                                    let plan_text = if c.subscription.is_empty() {
                                        plan
                                    } else {
                                        format!("{plan} ({})", c.subscription)
                                    };
                                    let _ = pill(
                                        ui,
                                        &truncate(&plan_text, 16),
                                        if c.is_paid == Some(true) { GREEN_LIGHT } else { MUTED },
                                    );
                                    match c.checked_in_today {
                                        Some(true) => {
                                            let _ = pill_solid(ui, "Yes", GREEN);
                                        }
                                        Some(false) => {
                                            let _ = pill(ui, "No", GOLD);
                                        }
                                        None => {
                                            ui.label(
                                                RichText::new("-")
                                                    .font(font_regular(12.0))
                                                    .color(MUTED),
                                            );
                                        }
                                    }
                                    let (state_label, state_color) = checkin_state_info(c);
                                    let _ = pill(ui, &state_label, state_color);
                                    ui.label(
                                        RichText::new(match c.streak_days {
                                            Some(d) => format!("{d} d"),
                                            None => "-".to_string(),
                                        })
                                        .font(font_bold(12.0))
                                        .color(GOLD),
                                    );
                                    ui.label(
                                        RichText::new(match &c.daily_credit {
                                            Some(v) if !v.is_empty() => format!("{v} cr"),
                                            _ => "-".to_string(),
                                        })
                                        .font(font_bold(12.0))
                                        .color(TEXT),
                                    );
                                    let detail = if !c.balance_error.is_empty() {
                                        c.balance_error.clone()
                                    } else if !c.checkin_message.is_empty() {
                                        c.checkin_message.clone()
                                    } else if !c.checkin_state.is_empty()
                                        && c.checkin_state != "not_run"
                                    {
                                        c.checkin_state.clone()
                                    } else {
                                        "-".to_string()
                                    };
                                    ui.label(
                                        RichText::new(truncate(&detail, 23))
                                            .font(font_regular(10.8))
                                            .color(if !c.balance_error.is_empty() {
                                                DANGER
                                            } else {
                                                MUTED
                                            }),
                                    )
                                    .on_hover_text(detail);
                                    ui.end_row();
                                }
                            });
                });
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

        if checkin_clicked {
            self.refresh_credits(true);
        }
        if refresh_credits_clicked {
            self.refresh_credits(false);
        }
    }
}
