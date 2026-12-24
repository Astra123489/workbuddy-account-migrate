//! Full Account Merge tab: diagnostics, account table with context actions,
//! merge direction picker and guarded merge / group repair actions.

use super::*;
use eframe::egui::Sense;

fn quota_status_text(info: &quota::AccountQuota) -> (String, Color32) {
    let primary = info
        .models
        .get("hy4-flash")
        .or_else(|| info.models.get("hy4-flash-free"))
        .or_else(|| info.models.get("deepseek-v4.1-flash"));
    if let Some(model) = primary {
        if model.is_capped || model.status == "exhausted" {
            let text = if model.status_str.trim().is_empty() {
                "Capped".to_string()
            } else {
                model.status_str.clone()
            };
            return (text, DANGER);
        }
    }
    if info.is_capped {
        return (
            if info.status_str.trim().is_empty() {
                "Capped".to_string()
            } else {
                info.status_str.clone()
            },
            DANGER,
        );
    }
    ("Available".to_string(), GREEN_LIGHT)
}

impl QuestApp {
    pub(super) fn merge_tab(&mut self, ui: &mut Ui) {
        let diag_busy = self.is_busy("diag");
        let mut diagnose_clicked = false;
        let mut quotas_clicked = false;
        tab_header(
            ui,
            Icon::Merge,
            GREEN_LIGHT,
            "Full Account Merge",
            "Move sessions, groups, memory and connectors from one account to another in the selected edition.",
            |ui| {
                if btn_small_icon(ui, Icon::Shield, "Free Quotas", ButtonKind::Secondary, true).clicked()
                {
                    quotas_clicked = true;
                }
                if btn_icon(
                    ui,
                    Icon::Refresh,
                    if diag_busy { "Diagnosing..." } else { "Diagnose / Refresh" },
                    ButtonKind::Primary,
                    !diag_busy,
                )
                .clicked()
                {
                    diagnose_clicked = true;
                }
            },
        );
        if quotas_clicked {
            self.open_quotas();
        }
        if diagnose_clicked {
            self.refresh_diagnostics();
        }

        let Some(diag) = self.diag.clone() else {
            card(ui, |ui| {
                if diag_busy {
                    empty_state(
                        ui,
                        Icon::Merge,
                        GREEN_LIGHT,
                        "Running diagnostics...",
                        "Inspecting the edition database, login snapshot, saved credentials and free-model quotas.",
                    );
                } else {
                    empty_state(
                        ui,
                        Icon::Merge,
                        GREEN_LIGHT,
                        "No diagnostics loaded",
                        "Click Diagnose / Refresh to inspect the active edition.",
                    );
                }
            });
            return;
        };

        // ------------------------------------------------------- diagnostics
        card(ui, |ui| {
            card_header(
                ui,
                Icon::Database,
                GREEN_LIGHT,
                "Edition Diagnostics",
                "What the tool found in the selected WorkBuddy data directory.",
            );
            ui.add_space(6.0);
            inset_frame().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Data directory")
                            .font(font_xbold(10.5))
                            .color(MUTED),
                    );
                    ui.label(
                        RichText::new(&diag.workbuddy_dir)
                            .font(font_mono(11.5))
                            .color(TEXT),
                    );
                });
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if diag.db_exists {
                        let _ = pill_icon(ui, Icon::Check, "DB ready", GREEN_LIGHT);
                    } else {
                        let _ = pill_icon(ui, Icon::Warning, "No database", DANGER);
                    }
                    if diag.has_mismatch {
                        let _ = pill_icon(ui, Icon::Warning, "Account mismatch", GOLD);
                    } else {
                        let _ = pill_icon(ui, Icon::Check, "Consistent", GREEN);
                    }
                    let _ = pill_icon(
                        ui,
                        Icon::Key,
                        &format!("{} saved login(s)", diag.saved_accounts.len()),
                        BLUE,
                    );
                    let _ = pill(
                        ui,
                        &format!("{} account(s) discovered", diag.total_accounts),
                        MUTED,
                    );
                    let _ = pill(ui, &diag.edition, PURPLE);
                });
            });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let client = if diag.client_nickname.is_empty() {
                    "-".to_string()
                } else {
                    format!("{} ({})", diag.client_nickname, short_id(&diag.client_login_uid))
                };
                let _ = pill(ui, &format!("Client login: {client}"), GREEN_LIGHT)
                    .on_hover_text(format!("Client login UID: {}", diag.client_login_uid));
                let _ = pill(
                    ui,
                    &format!(
                        "Storage JSON uid: {}",
                        if diag.storage_json_uid.is_empty() {
                            "-"
                        } else {
                            &diag.storage_json_uid
                        }
                    ),
                    TEXT_SOFT,
                );
                let _ = pill(
                    ui,
                    &format!(
                        "Daemon uid: {}",
                        if diag.daemon_uid.is_empty() {
                            "-"
                        } else {
                            &diag.daemon_uid
                        }
                    ),
                    TEXT_SOFT,
                );
            });
            if diag.has_mismatch {
                ui.add_space(6.0);
                callout_frame(GOLD).show(ui, |ui| {
                    ui.label(
                        RichText::new("Account Mismatch detected")
                            .font(font_xbold(13.0))
                            .color(GOLD),
                    );
                    ui.add_space(2.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "The client login UID, the legacy storage JSON UID and the daemon UID disagree. The client snapshot (primary.uid) is authoritative and WorkBuddy filters conversations by the logged-in user_id. Merge into the actual login, or switch to a clean saved login from the account table below.",
                            )
                            .font(font_regular(12.0))
                            .color(TEXT_SOFT),
                        )
                        .wrap(),
                    );
                    ui.add_space(3.0);
                    ui.label(
                        RichText::new(format!(
                            "Client snapshot (authoritative): {}   ·   Storage JSON: {}   ·   Daemon: {}",
                            if diag.client_login_uid.is_empty() { "-" } else { &diag.client_login_uid },
                            if diag.storage_json_uid.is_empty() { "-" } else { &diag.storage_json_uid },
                            if diag.daemon_uid.is_empty() { "-" } else { &diag.daemon_uid }
                        ))
                        .font(font_mono(10.8))
                        .color(MUTED),
                    );
                });
            }
        });
        ui.add_space(14.0);

        // ---------------------------------------------------------- accounts
        let accounts = diag.accounts.clone();
        let mut pending_switch: Option<String> = None;
        let mut pending_quota: Option<String> = None;
        let mut pending_focus_label = false;
        card(ui, |ui| {
            card_header_row(
                ui,
                Icon::Key,
                GREEN_LIGHT,
                "Accounts",
                "Click a row to select it. Right-click for actions. Double-click HY4 quota for full quota details, or another cell to edit its label.",
                |ui| {
                    if btn_small(ui, "Free Quotas", ButtonKind::Secondary, true).clicked() {
                        quotas_clicked = true;
                    }
                },
            );
            ui.add_space(6.0);
            if accounts.is_empty() {
                empty_state(
                    ui,
                    Icon::Database,
                    GREEN_LIGHT,
                    "No accounts found in this edition",
                    "Open WorkBuddy at least once with this edition selected, or point the Data Source card at a custom directory, then diagnose again.",
                );
            } else {
                table_viewport(ui, "acct_scroll", accounts.len(), 330.0, |ui| {
                        egui::Grid::new("wb_accounts_grid")
                            .num_columns(10)
                            .spacing([11.0, 7.0])
                            .striped(true)
                            .show(ui, |ui| {
                                for h in [
                                    "Account",
                                    "Status",
                                    "HY4 quota",
                                    "Account ID",
                                    "Sessions",
                                    "Groups",
                                    "Memory",
                                    "MCP",
                                    "Connectors",
                                    "Last used",
                                ] {
                                    ui.label(RichText::new(h).font(font_xbold(10.5)).color(MUTED));
                                }
                                ui.end_row();

                                for acc in &accounts {
                                    let selected = self.selected_account.as_deref()
                                        == Some(acc.user_id.as_str());
                                    let name = account_display_name(&acc.email, &acc.user_id);
                                    let label_text = format!(
                                        "{}{}",
                                        if selected { "> " } else { "" },
                                        truncate(&name, 30)
                                    );
                                    let mut context_switch = false;
                                    let mut context_quota = false;
                                    let mut context_source = false;
                                    let mut context_target = false;
                                    let mut context_label = false;

                                    let name_resp = ui
                                        .add(
                                            egui::Label::new(
                                                RichText::new(label_text)
                                                    .font(if acc.is_current {
                                                        font_xbold(12.2)
                                                    } else {
                                                        font_bold(12.2)
                                                    })
                                                    .color(if selected {
                                                        GREEN_LIGHT
                                                    } else if acc.is_current {
                                                        GREEN
                                                    } else {
                                                        TEXT
                                                    }),
                                            )
                                            .sense(Sense::click()),
                                        )
                                        .on_hover_text(format!(
                                            "{}\nAccount ID: {}\n{}",
                                            name,
                                            acc.user_id,
                                            if acc.is_current {
                                                "Current WorkBuddy login"
                                            } else if acc.has_saved_login {
                                                "Switchable saved login"
                                            } else {
                                                "No saved login credentials"
                                            }
                                        ));
                                    if name_resp.clicked() {
                                        self.selected_account = Some(acc.user_id.clone());
                                        self.label_uid = acc.user_id.clone();
                                        self.label_value = acc.email.clone();
                                    }
                                    if name_resp.double_clicked() {
                                        self.selected_account = Some(acc.user_id.clone());
                                        self.label_uid = acc.user_id.clone();
                                        self.label_value = acc.email.clone();
                                        pending_focus_label = true;
                                    }
                                    name_resp.context_menu(|ui| {
                                        let can_switch = !acc.is_current
                                            && acc.has_saved_login
                                            && !self.is_busy("switch");
                                        if ui
                                            .add_enabled(can_switch, egui::Button::new("Switch to this account"))
                                            .clicked()
                                        {
                                            context_switch = true;
                                            ui.close();
                                        }
                                        if ui.button("Free quota details").clicked() {
                                            context_quota = true;
                                            ui.close();
                                        }
                                        ui.separator();
                                        if ui.button("Set as merge source").clicked() {
                                            context_source = true;
                                            ui.close();
                                        }
                                        if ui.button("Set as merge target").clicked() {
                                            context_target = true;
                                            ui.close();
                                        }
                                        ui.separator();
                                        if ui.button("Edit label").clicked() {
                                            context_label = true;
                                            ui.close();
                                        }
                                    });
                                    if context_switch {
                                        pending_switch = Some(acc.user_id.clone());
                                    }
                                    if context_quota {
                                        pending_quota = Some(acc.user_id.clone());
                                    }
                                    if context_source {
                                        self.merge_source = acc.user_id.clone();
                                        ui.ctx().memory_mut(|m| {
                                            m.data.insert_temp(egui::Id::unique("wb_merge_source_flash"), acc.user_id.clone());
                                        });
                                    }
                                    if context_target {
                                        self.merge_target = acc.user_id.clone();
                                    }
                                    if context_label {
                                        self.selected_account = Some(acc.user_id.clone());
                                        self.label_uid = acc.user_id.clone();
                                        self.label_value = acc.email.clone();
                                        pending_focus_label = true;
                                    }

                                    // Status
                                    if acc.is_current {
                                        let _ = pill_solid(ui, "Current Login", GREEN);
                                    } else if acc.has_saved_login {
                                        let _ = pill(ui, "Switchable", BLUE);
                                    } else {
                                        let _ = pill(ui, "No saved login", MUTED);
                                    }

                                    // HY4 quota cell (double-click opens quota details)
                                    let (qtext, qcolor) = quota_status_text(&acc.quota_info);
                                    let quota_resp = ui
                                        .add(
                                            egui::Label::new(
                                                RichText::new(truncate(&acc.hy4_quota_str, 24))
                                                    .font(font_bold(12.0))
                                                    .color(if acc.hy4_is_capped { DANGER } else { qcolor }),
                                            )
                                            .sense(Sense::click()),
                                        )
                                        .on_hover_text(format!(
                                            "HY4 quota: {}\nState: {}\nDouble-click for full quota details",
                                            acc.hy4_quota_str, qtext
                                        ));
                                    if quota_resp.double_clicked() {
                                        pending_quota = Some(acc.user_id.clone());
                                    }

                                    ui.label(
                                        RichText::new(short_id(&acc.user_id))
                                            .font(font_mono(11.0))
                                            .color(MUTED),
                                    )
                                    .on_hover_text(&acc.user_id);
                                    ui.label(
                                        RichText::new(acc.sessions_count.to_string())
                                            .font(font_bold(12.0))
                                            .color(TEXT),
                                    )
                                    .on_hover_text("Sessions owned by this account");
                                    ui.label(
                                        RichText::new(acc.groups_count.to_string())
                                            .font(font_bold(12.0))
                                            .color(TEXT),
                                    );
                                    ui.label(
                                        RichText::new(&acc.memory_str)
                                            .font(font_bold(12.0))
                                            .color(TEXT),
                                    );
                                    ui.label(
                                        RichText::new(acc.mcp_count.to_string())
                                            .font(font_bold(12.0))
                                            .color(TEXT_SOFT),
                                    );
                                    ui.label(
                                        RichText::new(&acc.conn_str)
                                            .font(font_bold(12.0))
                                            .color(TEXT_SOFT),
                                    );
                                    ui.label(
                                        RichText::new(&acc.last_used_str)
                                            .font(font_regular(11.5))
                                            .color(MUTED),
                                    );
                                    ui.end_row();
                                }
                            });
                });
            }
            ui.add_space(8.0);

            let has_sel = self.selected_account.is_some();
            let selected_is_current = self
                .selected_account
                .as_ref()
                .map(|uid| {
                    accounts
                        .iter()
                        .find(|a| &a.user_id == uid)
                        .map(|a| a.is_current)
                        .unwrap_or(false)
                })
                .unwrap_or(false);
            ui.horizontal_wrapped(|ui| {
                let switch_enabled = has_sel && !selected_is_current && !self.is_busy("switch");
                let label = if self.is_busy("switch") {
                    "Switching..."
                } else {
                    "Switch WorkBuddy Login"
                };
                if btn_icon(ui, Icon::Key, label, ButtonKind::Primary, switch_enabled).clicked() {
                    if let Some(uid) = self.selected_account.clone() {
                        pending_switch = Some(uid);
                    }
                }
                ui.label(
                    RichText::new("Switching closes WorkBuddy, activates the saved credentials and restarts it.")
                        .font(font_regular(11.5))
                        .color(MUTED),
                );
            });
            if let Some(uid) = self.selected_account.clone() {
                ui.add_space(4.0);
                inset_frame().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("Gmail / nickname label")
                                .font(font_bold(11.0))
                                .color(MUTED),
                        );
                        let input = ui.add(
                            egui::TextEdit::singleline(&mut self.label_value)
                                .id(egui::Id::unique("wb_acct_label_input"))
                                .hint_text("label for this account")
                                .desired_width(280.0)
                                .font(font_regular(12.5))
                                .text_color(TEXT)
                                .frame(
                                    egui::Frame::new()
                                        .fill(NORI_FIELD)
                                        .stroke(egui::Stroke::new(1.0, NORI_MATTE_EDGE))
                                        .corner_radius(egui::CornerRadius::same(RADIUS_LG))
                                        .inner_margin(egui::Margin::symmetric(10, 7)),
                                ),
                        );
                        if input.changed() {
                            self.label_uid = uid.clone();
                        }
                        if btn_small(ui, "Save Label", ButtonKind::Primary, true).clicked() {
                            self.save_account_label(&uid);
                        }
                        ui.label(
                            RichText::new(format!("uid {}", short_id(&uid)))
                                .font(font_mono(10.5))
                                .color(MUTED),
                        )
                        .on_hover_text(&uid);
                    });
                });
                if pending_focus_label {
                    ui.ctx()
                        .memory_mut(|m| m.request_focus(egui::Id::unique("wb_acct_label_input")));
                }
            }
        });
        ui.add_space(14.0);

        // ----------------------------------------------------- merge direction
        let accounts_for_combo = accounts.clone();
        card(ui, |ui| {
            card_header(
                ui,
                Icon::Merge,
                GREEN_LIGHT,
                "Merge Direction",
                "A full safety backup is created automatically before anything is moved. Close WorkBuddy first.",
            );
            ui.add_space(6.0);
            let account_label = |uid: &str| -> String {
                if uid.is_empty() {
                    return String::new();
                }
                let name = accounts_for_combo
                    .iter()
                    .find(|a| a.user_id == uid)
                    .map(|a| account_display_name(&a.email, &a.user_id))
                    .unwrap_or_else(|| uid.to_string());
                format!("{} ({})", truncate(&name, 30), short_id(uid))
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Source account")
                        .font(font_xbold(10.5))
                        .color(MUTED),
                );
                egui::ComboBox::from_id_salt("merge_source")
                    .width(290.0)
                    .selected_text(if self.merge_source.is_empty() {
                        "Select source account".to_string()
                    } else {
                        account_label(&self.merge_source)
                    })
                    .show_ui(ui, |ui| {
                        for acc in &accounts_for_combo {
                            ui.selectable_value(
                                &mut self.merge_source,
                                acc.user_id.clone(),
                                account_label(&acc.user_id),
                            );
                        }
                    });
                ui.add_space(4.0);
                if btn_small_icon(ui, Icon::Refresh, "Swap", ButtonKind::Secondary, !accounts_for_combo.is_empty())
                    .clicked()
                {
                    std::mem::swap(&mut self.merge_source, &mut self.merge_target);
                }
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Target account")
                        .font(font_xbold(10.5))
                        .color(MUTED),
                );
                egui::ComboBox::from_id_salt("merge_target")
                    .width(290.0)
                    .selected_text(if self.merge_target.is_empty() {
                        "Select target account".to_string()
                    } else {
                        account_label(&self.merge_target)
                    })
                    .show_ui(ui, |ui| {
                        for acc in &accounts_for_combo {
                            ui.selectable_value(
                                &mut self.merge_target,
                                acc.user_id.clone(),
                                account_label(&acc.user_id),
                            );
                        }
                    });
            });
            ui.add_space(8.0);
            let _ = check_row(
                ui,
                &mut self.reset_mapping,
                "Reset EdgeSync cloud mapping (recommended: forces cloud sync for the target account)",
            );
            ui.add_space(8.0);

            let same = !self.merge_source.is_empty() && self.merge_source == self.merge_target;
            let can_merge = !self.merge_source.is_empty()
                && !self.merge_target.is_empty()
                && !same
                && !self.is_busy("merge");

            if self.confirm_merge {
                callout_frame(DANGER).show(ui, |ui| {
                    ui.label(
                        RichText::new("Confirm Full Account Merge")
                            .font(font_xbold(13.5))
                            .color(DANGER),
                    );
                    ui.add_space(2.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "Move all sessions, groups, memory and connectors from {} to {}.{} A safety backup is written first. Close WorkBuddy before confirming.",
                                truncate(&account_label(&self.merge_source), 44),
                                truncate(&account_label(&self.merge_target), 44),
                                if self.reset_mapping {
                                    " EdgeSync cloud mappings belonging to the source account will be removed."
                                } else {
                                    ""
                                }
                            ))
                            .font(font_regular(12.2))
                            .color(TEXT_SOFT),
                        )
                        .wrap(),
                    );
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        if btn_icon(
                            ui,
                            Icon::Merge,
                            &format!(
                                "Confirm Merge: {} -> {}",
                                short_id(&self.merge_source),
                                short_id(&self.merge_target)
                            ),
                            ButtonKind::Danger,
                            can_merge,
                        )
                        .clicked()
                        {
                            self.confirm_merge = false;
                            self.start_account_merge();
                        }
                        if btn(ui, "Cancel", ButtonKind::Secondary, true).clicked() {
                            self.confirm_merge = false;
                        }
                    });
                });
            } else if self.confirm_repair {
                callout_frame(GOLD).show(ui, |ui| {
                    ui.label(
                        RichText::new("Confirm Repair Groups")
                            .font(font_xbold(13.5))
                            .color(GOLD),
                    );
                    ui.add_space(2.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "Re-adopt groups and sessions that point to another owner into the target account {}, and merge same-name groups into a single group keeping all their sessions. A safety backup is written first.",
                                truncate(&account_label(&self.merge_target), 48)
                            ))
                            .font(font_regular(12.2))
                            .color(TEXT_SOFT),
                        )
                        .wrap(),
                    );
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        let repair_enabled = !self.merge_target.is_empty()
                            && !self.is_busy("repair");
                        if btn_icon(
                            ui,
                            Icon::Shield,
                            &format!("Confirm Repair: {}", short_id(&self.merge_target)),
                            ButtonKind::Gold,
                            repair_enabled,
                        )
                        .clicked()
                        {
                            self.confirm_repair = false;
                            self.repair_groups();
                        }
                        if btn(ui, "Cancel", ButtonKind::Secondary, true).clicked() {
                            self.confirm_repair = false;
                        }
                    });
                });
            } else {
                ui.horizontal_wrapped(|ui| {
                    let merge_label = if self.is_busy("merge") {
                        "Merging..."
                    } else {
                        "Start Full Account Merge"
                    };
                    if btn_icon(ui, Icon::Merge, merge_label, ButtonKind::Primary, can_merge).clicked()
                    {
                        self.confirm_merge = true;
                    }
                    let repair_enabled = !self.merge_target.is_empty() && !self.is_busy("repair");
                    let repair_label = if self.is_busy("repair") {
                        "Repairing..."
                    } else {
                        "Repair & Merge Groups"
                    };
                    if btn_icon(
                        ui,
                        Icon::Shield,
                        repair_label,
                        ButtonKind::Secondary,
                        repair_enabled,
                    )
                    .clicked()
                    {
                        self.confirm_repair = true;
                    }
                    if same {
                        let _ = pill_icon(ui, Icon::Warning, "Source and target are the same", GOLD);
                    }
                    if self.is_busy("merge") || self.is_busy("repair") {
                        let _ = pill_icon(ui, Icon::Clock, "Working on it...", GOLD);
                    }
                });
                if !accounts_for_combo.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Repair & Merge Groups fixes group ownership after a merge and merges same-name groups into one. Select a target account first.")
                            .font(font_regular(11.5))
                            .color(MUTED),
                    );
                }
            }
        });

        if quotas_clicked {
            self.open_quotas();
        }
        if let Some(uid) = pending_switch {
            self.switch_active_account(&uid);
        } else if let Some(uid) = pending_quota {
            self.open_quota_detail(&uid);
        }
    }
}
