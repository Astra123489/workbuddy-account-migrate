//! Tasks & Todos Recovery tab: browse historical task / todo lists, restore
//! them into the current or a chosen session, or export TaskCreate commands.

use super::*;
use eframe::egui::Sense;

impl QuestApp {
    pub(super) fn tasks_tab(&mut self, ui: &mut Ui) {
        let mut refresh_clicked = false;
        tab_header(
            ui,
            Icon::Tasks,
            GOLD,
            "Tasks & Todos Recovery",
            "Browse historical task and todo lists left behind by old sessions and restore them into the current conversation.",
            |ui| {
                let busy = self.is_busy("tasks");
                if btn_icon(
                    ui,
                    Icon::Refresh,
                    if busy { "Loading..." } else { "Refresh Tasks" },
                    ButtonKind::Primary,
                    !busy,
                )
                .clicked()
                {
                    refresh_clicked = true;
                }
            },
        );
        if refresh_clicked {
            self.refresh_tasks();
        }

        // ---------------------------------------------------------- target picker
        card(ui, |ui| {
            card_header(
                ui,
                Icon::Target,
                GOLD,
                "Restore Target",
                "Auto restores pending tasks from every session. Selecting a session restores every task recorded for that session.",
            );
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Target session")
                        .font(font_xbold(10.5))
                        .color(MUTED),
                );
                let selected_text = if self.task_target.is_empty() {
                    "Auto (current session, pending tasks only)".to_string()
                } else {
                    let title = self
                        .task_sessions
                        .iter()
                        .find(|s| json_text(s, "id") == self.task_target)
                        .map(|s| json_text(s, "title"))
                        .unwrap_or_default();
                    format!(
                        "{} ({})",
                        truncate(
                            if title.is_empty() { "(Untitled session)" } else { &title },
                            40
                        ),
                        short_id(&self.task_target)
                    )
                };
                egui::ComboBox::from_id_salt("task_target")
                    .width(360.0)
                    .selected_text(selected_text)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.task_target,
                            String::new(),
                            "Auto (current session, pending tasks only)",
                        );
                        for s in &self.task_sessions {
                            let sid = json_text(s, "id");
                            let title = json_text(s, "title");
                            let owner = json_text(s, "user_email");
                            let label = format!(
                                "{} ({}){}",
                                truncate(
                                    if title.is_empty() { "(Untitled session)" } else { &title },
                                    40
                                ),
                                short_id(&sid),
                                if owner.is_empty() {
                                    String::new()
                                } else {
                                    format!(" - {}", truncate(&owner, 24))
                                }
                            );
                            ui.selectable_value(&mut self.task_target, sid.clone(), label);
                        }
                    });
                if !self.task_target.is_empty()
                    && btn_small_icon(ui, Icon::Close, "Clear Target", ButtonKind::Secondary, true)
                        .clicked()
                {
                    self.task_target.clear();
                }
                if !self.task_sessions.is_empty() {
                    let _ = pill(ui, &format!("{} session(s) available", self.task_sessions.len()), BLUE);
                }
            });
        });
        ui.add_space(14.0);

        // ------------------------------------------------------------- task table
        let rows = self.tasks.clone();
        card(ui, |ui| {
            card_header_row(
                ui,
                Icon::Tasks,
                GOLD,
                "Historical Tasks",
                &format!("{} record(s) under tasks/ and todos/", rows.len()),
                |ui| {
                    if self.tasks_loaded && !rows.is_empty() {
                        let _ = pill_icon(
                            ui,
                            Icon::Database,
                            &format!("{} file(s)", rows.len()),
                            GOLD,
                        );
                    }
                },
            );
            ui.add_space(6.0);
            if !self.tasks_loaded {
                if self.is_busy("tasks") {
                    empty_state(
                        ui,
                        Icon::Tasks,
                        GOLD,
                        "Loading historical tasks...",
                        "Scanning tasks/ and todos/ folders for this edition.",
                    );
                } else {
                    empty_state(
                        ui,
                        Icon::Tasks,
                        GOLD,
                        "Task history not loaded yet",
                        "Click Refresh Tasks to scan the tasks/ and todos/ folders.",
                    );
                }
            } else if rows.is_empty() {
                empty_state(
                    ui,
                    Icon::Tasks,
                    GOLD,
                    "No historical task data found",
                    "No tasks/ or todos/ records exist for this edition yet. Complete a task list in WorkBuddy and refresh.",
                );
            } else {
                let mut toggle_sid: Option<String> = None;
                table_viewport(ui, "tasks_table_scroll", rows.len(), 300.0, |ui| {
                        egui::Grid::new("wb_tasks_grid")
                            .num_columns(5)
                            .spacing([18.0, 7.0])
                            .striped(true)
                            .show(ui, |ui| {
                                for h in ["Session", "Kind", "Count", "Session ID", "Path"] {
                                    ui.label(RichText::new(h).font(font_xbold(10.5)).color(MUTED));
                                }
                                ui.end_row();
                                for row in &rows {
                                    let selected = !self.task_target.is_empty()
                                        && self.task_target == row.session_id;
                                    let prefix = if selected { "> " } else { "" };
                                    let title = if row.session_title.is_empty() {
                                        "(Untitled session)".to_string()
                                    } else {
                                        row.session_title.clone()
                                    };
                                    let resp = ui
                                        .add(
                                            egui::Label::new(
                                                RichText::new(format!(
                                                    "{prefix}{}",
                                                    truncate(&title, 54)
                                                ))
                                                .font(if selected {
                                                    font_xbold(12.2)
                                                } else {
                                                    font_bold(12.2)
                                                })
                                                .color(if selected { GOLD } else { TEXT }),
                                            )
                                            .sense(Sense::click()),
                                        )
                                        .on_hover_text(format!("{title}\nSession {}", row.session_id));
                                    if resp.clicked() {
                                        toggle_sid = Some(if selected {
                                            String::new()
                                        } else {
                                            row.session_id.clone()
                                        });
                                    }
                                    let kind_color = if row.kind == "tasks" { GOLD } else { BLUE };
                                    let _ = pill(
                                        ui,
                                        &row.kind.to_uppercase(),
                                        kind_color,
                                    );
                                    ui.label(
                                        RichText::new(row.count.to_string())
                                            .font(font_xbold(12.2))
                                            .color(TEXT),
                                    );
                                    ui.label(
                                        RichText::new(short_id(&row.session_id))
                                            .font(font_mono(10.8))
                                            .color(MUTED),
                                    )
                                    .on_hover_text(&row.session_id);
                                    ui.label(
                                        RichText::new(truncate(&row.path, 44))
                                            .font(font_mono(10.5))
                                            .color(MUTED),
                                    )
                                    .on_hover_text(&row.path);
                                    ui.end_row();
                                }
                            });
                });
                if let Some(sid) = toggle_sid {
                    self.task_target = sid;
                    self.confirm_restore = false;
                }
            }
            ui.add_space(10.0);
            let restore_busy = self.is_busy("restore");
            let commands_busy = self.is_busy("commands");

            if self.confirm_restore {
                let accent = if self.task_target.is_empty() { GOLD } else { BLUE };
                callout_frame(accent).show(ui, |ui| {
                    ui.label(
                        RichText::new("Confirm Task Restore")
                            .font(font_xbold(13.5))
                            .color(accent),
                    );
                    ui.add_space(2.0);
                    let body = if self.task_target.is_empty() {
                        "Restore every pending task from all sessions into the current session's task folder.".to_string()
                    } else {
                        let title = self
                            .task_sessions
                            .iter()
                            .find(|s| json_text(s, "id") == self.task_target)
                            .map(|s| json_text(s, "title"))
                            .unwrap_or_default();
                        format!(
                            "Restore every recorded task from session {} ({}) into the current session's task folder.",
                            truncate(if title.is_empty() { "(Untitled)" } else { &title }, 44),
                            short_id(&self.task_target)
                        )
                    };
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "{body} Close WorkBuddy if the restore fails because files are locked."
                            ))
                            .font(font_regular(12.2))
                            .color(TEXT_SOFT),
                        )
                        .wrap(),
                    );
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        let enabled = !restore_busy && !rows.is_empty();
                        let label = if self.task_target.is_empty() {
                            "Confirm Restore: all pending tasks".to_string()
                        } else {
                            format!("Confirm Restore: every task of {}", short_id(&self.task_target))
                        };
                        if btn_icon(
                            ui,
                            Icon::Tasks,
                            &label,
                            ButtonKind::Danger,
                            enabled,
                        )
                        .clicked()
                        {
                            self.confirm_restore = false;
                            self.restore_tasks();
                        }
                        if btn(ui, "Cancel", ButtonKind::Secondary, true).clicked() {
                            self.confirm_restore = false;
                        }
                    });
                });
            } else {
                ui.horizontal_wrapped(|ui| {
                    if btn_icon(
                        ui,
                        Icon::Tasks,
                        if restore_busy {
                            "Restoring..."
                        } else {
                            "Restore Selected Tasks to Current Session"
                        },
                        ButtonKind::Primary,
                        !restore_busy && !rows.is_empty(),
                    )
                    .clicked()
                    {
                        self.confirm_restore = true;
                    }
                    if btn_small_icon(
                        ui,
                        Icon::Copy,
                        if commands_busy {
                            "Generating..."
                        } else {
                            "Generate TaskCreate Commands"
                        },
                        ButtonKind::Secondary,
                        !commands_busy && !rows.is_empty(),
                    )
                    .clicked()
                    {
                        self.generate_task_commands();
                    }
                });
            }
        });
        ui.add_space(14.0);

        // ---------------------------------------------------------- TaskCreate list
        if !self.task_commands.is_empty() {
            let text = serde_json::to_string_pretty(&Value::Array(self.task_commands.clone()))
                .unwrap_or_else(|_| "[]".to_string());
            let mut copy_clicked = false;
            let mut clear_clicked = false;
            card(ui, |ui| {
                card_header_row(
                    ui,
                    Icon::Copy,
                    GREEN_LIGHT,
                    "TaskCreate Commands",
                    &format!(
                        "{} pending task(s) ready to paste into an agent prompt.",
                        self.task_commands.len()
                    ),
                    |ui| {
                        if btn_small_icon(ui, Icon::Copy, "Copy", ButtonKind::Primary, true).clicked()
                        {
                            copy_clicked = true;
                        }
                        if btn_small_icon(ui, Icon::Trash, "Clear", ButtonKind::Secondary, true)
                            .clicked()
                        {
                            clear_clicked = true;
                        }
                    },
                );
                ui.add_space(6.0);
                inset_frame().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                table_viewport(ui, "wb_commands_scroll", text.lines().count().max(1), 230.0, |ui| {
                    ui.label(
                        RichText::new(&text)
                            .font(font_mono(11.0))
                            .color(GREEN_LIGHT),
                    );
                });
                });
            });
            if copy_clicked {
                ui.ctx().copy_text(text);
                self.push_log("TaskCreate commands copied to the clipboard.");
                self.push_toast(
                    ToastKind::Success,
                    "Copied to clipboard",
                    format!("{} TaskCreate command(s) copied.", self.task_commands.len()),
                    0,
                );
            }
            if clear_clicked {
                self.task_commands.clear();
                self.push_log("TaskCreate command list cleared.");
            }
        }
    }
}
