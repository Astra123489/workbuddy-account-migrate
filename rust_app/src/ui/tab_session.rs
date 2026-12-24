//! Single Session Migration tab: browse sessions of one edition, inspect the
//! working directory and conflicts, then copy / move / reassign one conversation.

use super::*;
use eframe::egui::Sense;

impl QuestApp {
    fn session_edition_pick(&mut self, from: bool, edition: Edition) {
        if from {
            if self.sess_from == edition {
                return;
            }
            self.sess_from = edition;
            self.sessions_loaded = false;
            self.sess_selected = None;
            self.sess_preview = None;
            self.sess_confirm = false;
            self.sessions.clear();
            self.refresh_sessions();
        } else {
            if self.sess_to == edition {
                return;
            }
            self.sess_to = edition;
            self.sess_preview = None;
            self.sess_confirm = false;
            self.refresh_session_targets();
            self.refresh_preview();
        }
    }

    pub(super) fn session_tab(&mut self, ui: &mut Ui) {
        let mut refresh_clicked = false;
        tab_header(
            ui,
            Icon::Session,
            PURPLE,
            "Single Session Migration",
            "Copy or move one conversation between editions, or clone / reassign it inside the same edition.",
            |ui| {
                let busy = self.is_busy("sessions");
                if btn_icon(
                    ui,
                    Icon::Refresh,
                    if busy { "Loading..." } else { "Refresh List" },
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
            self.refresh_sessions();
        }

        // ------------------------------------------------------- route controls
        card(ui, |ui| {
            card_header(
                ui,
                Icon::Sliders,
                PURPLE,
                "Migration Route",
                "Copy / Move applies when source and destination are the same edition; cross-edition migration always copies into the destination edition.",
            );
            ui.add_space(6.0);
            let mut from_pick: Option<Edition> = None;
            let mut to_pick: Option<Edition> = None;
            let mut swap_clicked = false;

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("FROM EDITION").font(font_xbold(10.5)).color(MUTED));
                if let Some(index) = segmented(
                    ui,
                    "sess_from_ed",
                    &[
                        ("INTL", self.sess_from == Edition::Intl),
                        ("DOMESTIC", self.sess_from == Edition::Domestic),
                    ],
                    true,
                ) {
                    let ed = if index == 0 { Edition::Intl } else { Edition::Domestic };
                    if ed != self.sess_from {
                        from_pick = Some(ed);
                    }
                }
                if btn_small_icon(ui, Icon::Refresh, "Swap", ButtonKind::Secondary, true).clicked() {
                    swap_clicked = true;
                }
                ui.label(RichText::new("TO EDITION").font(font_xbold(10.5)).color(MUTED));
                if let Some(index) = segmented(
                    ui,
                    "sess_to_ed",
                    &[
                        ("INTL", self.sess_to == Edition::Intl),
                        ("DOMESTIC", self.sess_to == Edition::Domestic),
                    ],
                    true,
                ) {
                    let ed = if index == 0 { Edition::Intl } else { Edition::Domestic };
                    if ed != self.sess_to {
                        to_pick = Some(ed);
                    }
                }
                if self.sess_from == self.sess_to {
                    let _ = pill(ui, "Same edition", BLUE);
                } else {
                    let _ = pill_icon(ui, Icon::ArrowRight, "Cross edition", GREEN_LIGHT);
                }
            });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("MODE").font(font_xbold(10.5)).color(MUTED));
                if let Some(index) = segmented(
                    ui,
                    "sess_mode",
                    &[
                        ("COPY (CLONE - KEEP SOURCE)", self.sess_copy),
                        ("MOVE (DELETE FROM SOURCE)", !self.sess_copy),
                    ],
                    true,
                ) {
                    self.sess_copy = index == 0;
                }
                ui.label(RichText::new("ON CONFLICT").font(font_xbold(10.5)).color(MUTED));
                let conflict_labels = ["Overwrite existing target", "Keep newer session", "Skip conflict"];
                egui::ComboBox::from_id_salt("sess_conflict")
                    .width(220.0)
                    .selected_text(conflict_labels[self.sess_conflict.min(2)])
                    .show_ui(ui, |ui| {
                        for (i, label) in conflict_labels.iter().enumerate() {
                            ui.selectable_value(&mut self.sess_conflict, i, *label);
                        }
                    });
            });
            if let Some(ed) = from_pick {
                self.session_edition_pick(true, ed);
            }
            if let Some(ed) = to_pick {
                self.session_edition_pick(false, ed);
            }
            if swap_clicked {
                std::mem::swap(&mut self.sess_from, &mut self.sess_to);
                self.sessions_loaded = false;
                self.sess_selected = None;
                self.sess_preview = None;
                self.sess_confirm = false;
                self.sessions.clear();
                self.refresh_sessions();
            }
        });
        ui.add_space(14.0);

        // -------------------------------------------------------- session list
        let from_ed = self.sess_from;
        let sessions = self.sessions.clone();
        let filtered = filtered_sessions(&sessions, &self.sess_query);
        let mut select_sid: Option<String> = None;
        card(ui, |ui| {
            card_header_row(
                ui,
                Icon::Session,
                PURPLE,
                &format!("Sessions in {}", edition_label(from_ed)),
                &format!("{} of {} shown", filtered.len(), sessions.len()),
                |ui| {
                    ui.label(RichText::new("FILTER").font(font_xbold(10.5)).color(MUTED));
                    let input = text_input(
                        ui,
                        &mut self.sess_query,
                        "Filter by title, id, owner, path...",
                        280.0,
                    );
                    if input.changed() {
                        self.sess_confirm = false;
                        self.ensure_session_selection();
                    }
                },
            );
            ui.add_space(6.0);
            if !self.sessions_loaded {
                if self.is_busy("sessions") {
                    empty_state(
                        ui,
                        Icon::Session,
                        PURPLE,
                        "Loading sessions...",
                        "Reading the sessions table from the source edition database.",
                    );
                } else {
                    empty_state(
                        ui,
                        Icon::Session,
                        PURPLE,
                        "Sessions not loaded yet",
                        "Click Refresh List to read sessions from the selected edition.",
                    );
                }
            } else if filtered.is_empty() {
                empty_state(
                    ui,
                    Icon::Session,
                    PURPLE,
                    if sessions.is_empty() {
                        "No sessions found in this edition"
                    } else {
                        "No sessions match the current filter"
                    },
                    if sessions.is_empty() {
                        "Open WorkBuddy in this edition or check the Data Source card, then refresh."
                    } else {
                        "Clear or shorten the filter to see more conversations."
                    },
                );
            } else {
                table_viewport(ui, "sess_table_scroll", filtered.len(), 310.0, |ui| {
                        egui::Grid::new("wb_sessions_grid")
                            .num_columns(5)
                            .spacing([11.0, 7.0])
                            .striped(true)
                            .show(ui, |ui| {
                                for h in [
                                    "TITLE",
                                    "WORKING DIRECTORY",
                                    "SESSION ID",
                                    "OWNER",
                                    "LAST ACTIVITY",
                                ] {
                                    ui.label(RichText::new(h).font(font_xbold(10.5)).color(MUTED));
                                }
                                ui.end_row();
                                for s in &filtered {
                                    let sid = json_text(s, "id");
                                    let selected = self.sess_selected.as_deref() == Some(sid.as_str());
                                    let raw_title = json_text(s, "title");
                                    let title = if raw_title.is_empty() {
                                        "(Untitled session)".to_string()
                                    } else {
                                        raw_title
                                    };
                                    let prefix = if selected { "> " } else { "" };
                                    let resp = ui
                                        .add(
                                            egui::Label::new(
                                                RichText::new(format!(
                                                    "{prefix}{}",
                                                    truncate(&title, 34)
                                                ))
                                                .font(if selected {
                                                    font_xbold(12.2)
                                                } else {
                                                    font_bold(12.2)
                                                })
                                                .color(if selected { PURPLE } else { TEXT }),
                                            )
                                            .sense(Sense::click()),
                                        )
                                        .on_hover_text(&title);
                                    if resp.clicked() && !selected {
                                        select_sid = Some(sid.clone());
                                    }
                                    let cwd = json_text(s, "cwd");
                                    let cwd_display = if cwd.is_empty() {
                                        "-".to_string()
                                    } else {
                                        truncate(&cwd, 25)
                                    };
                                    ui.label(
                                        RichText::new(cwd_display)
                                            .font(font_mono(10.2))
                                            .color(if cwd.is_empty() { MUTED } else { TEXT_SOFT }),
                                    )
                                    .on_hover_text(if cwd.is_empty() {
                                        "No working directory recorded".to_string()
                                    } else {
                                        cwd.clone()
                                    });
                                    ui.label(
                                        RichText::new(&sid)
                                            .font(font_mono(9.8))
                                            .color(MUTED),
                                    )
                                    .on_hover_text(&sid);
                                    let owner = {
                                        let email = json_text(s, "user_email");
                                        let uid = json_text(s, "user_id");
                                        if email.is_empty() {
                                            short_id(&uid)
                                        } else {
                                            truncate(&email, 25)
                                        }
                                    };
                                    let owner_tip = {
                                        let email = json_text(s, "user_email");
                                        let uid = json_text(s, "user_id");
                                        format!(
                                            "{}\nAccount ID: {}",
                                            if email.is_empty() { "(no email)" } else { &email },
                                            uid
                                        )
                                    };
                                    ui.label(
                                        RichText::new(owner)
                                            .font(font_bold(11.5))
                                            .color(TEXT_SOFT),
                                    )
                                    .on_hover_text(owner_tip);
                                    let activity = json_text(s, "last_activity_at");
                                    let activity_short = if activity.chars().count() >= 16 {
                                        activity.chars().take(16).collect::<String>().replace('T', " ")
                                    } else {
                                        activity.clone()
                                    };
                                    ui.label(
                                        RichText::new(if activity.is_empty() {
                                            "-".to_string()
                                        } else {
                                            activity_short
                                        })
                                        .font(font_regular(11.2))
                                        .color(MUTED),
                                    )
                                    .on_hover_text(if activity.is_empty() {
                                        "No activity timestamp".to_string()
                                    } else {
                                        format!(
                                            "{}\nStatus: {}",
                                            activity,
                                            json_text(s, "status")
                                        )
                                    });
                                    ui.end_row();
                                }
                            });
                });
            }
        });
        if let Some(sid) = select_sid {
            self.sess_selected = Some(sid);
            self.sess_preview = None;
            self.sess_confirm = false;
            self.refresh_preview();
        }
        ui.add_space(14.0);

        // ----------------------------------------------------- selected details
        let Some((info, target_row, title_clash)) = self.sess_preview.clone() else {
            card(ui, |ui| {
                card_header(
                    ui,
                    Icon::Target,
                    PURPLE,
                    "Selected Session",
                    "Pick a row above to inspect it, preview conflicts and migrate it.",
                );
                ui.add_space(6.0);
                if self.sessions_loaded && !filtered.is_empty() && self.is_busy("session") {
                    ui.horizontal(|ui| {
                        let _ = pill_icon(ui, Icon::Clock, "Migrating...", PURPLE);
                    });
                } else {
                    empty_state(
                        ui,
                        Icon::Target,
                        PURPLE,
                        "No session selected",
                        "Select a session above to inspect its owner, transcript and working directory.",
                    );
                }
            });
            return;
        };

        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let _ = icon_tile(ui, Icon::Session, PURPLE, 34.0);
                ui.label(
                    RichText::new(format!("Selected: {}", info.display_title()))
                        .font(font_xbold(17.0))
                        .color(TEXT),
                );
                let _ = pill(ui, "SESSION ID", BLUE);
                if info.has_tasks {
                    let _ = pill_icon(ui, Icon::Tasks, "Has tasks", GOLD);
                }
            });
            ui.add(
                egui::Label::new(
                    RichText::new(&info.session_id)
                        .font(font_mono(11.0))
                        .color(MUTED),
                )
                .wrap(),
            );
            ui.add_space(8.0);

            inset_frame().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                egui::Grid::new("wb_session_info_grid")
                    .num_columns(4)
                    .spacing([18.0, 6.0])
                    .show(ui, |ui| {
                        let field = |ui: &mut Ui, label: &str| {
                            ui.label(RichText::new(label).font(font_xbold(10.5)).color(MUTED));
                        };
                        field(ui, "OWNER");
                        ui.label(
                            RichText::new(format!(
                                "{} ({})",
                                if info.user_id.is_empty() { "-" } else { &info.user_id },
                                &info.edition
                            ))
                            .font(font_mono(11.0))
                            .color(TEXT),
                        );
                        field(ui, "MODEL");
                        ui.label(
                            RichText::new(if info.model.is_empty() { "-" } else { &info.model })
                                .font(font_bold(12.0))
                                .color(TEXT),
                        );
                        ui.end_row();

                        field(ui, "MESSAGES");
                        ui.label(
                            RichText::new(format!(
                                "{} total ({} user / {} assistant / {} tool calls)",
                                info.messages, info.user_messages, info.assistant_messages, info.tool_calls
                            ))
                            .font(font_regular(12.0))
                            .color(TEXT),
                        );
                        field(ui, "TRANSCRIPT");
                        ui.label(
                            RichText::new(format!(
                                "{} lines, {}",
                                info.line_count,
                                session::fmt_size(info.file_size)
                            ))
                            .font(font_regular(12.0))
                            .color(TEXT),
                        );
                        ui.end_row();

                        field(ui, "CREATED");
                        ui.label(
                            RichText::new(session::fmt_time(info.created_at))
                                .font(font_regular(12.0))
                                .color(TEXT),
                        );
                        field(ui, "LAST ACTIVE");
                        ui.label(
                            RichText::new(session::fmt_time(info.effective_last_ts()))
                                .font(font_regular(12.0))
                                .color(TEXT),
                        );
                        ui.end_row();

                        field(ui, "WORKING DIR");
                        ui.label(
                            RichText::new(if info.cwd.is_empty() {
                                "-".to_string()
                            } else {
                                info.cwd.clone()
                            })
                            .font(font_mono(11.0))
                            .color(if info.cwd.is_empty() { MUTED } else { TEXT_SOFT }),
                        );
                        field(ui, "FILES");
                        ui.label(
                            RichText::new(format!("{} file(s)", info.files.len()))
                                .font(font_bold(12.0))
                                .color(TEXT),
                        )
                        .on_hover_text(
                            info.files
                                .iter()
                                .map(|p| p.display().to_string())
                                .collect::<Vec<_>>()
                                .join("\n"),
                        );
                        ui.end_row();
                    });
            });
            if !info.last_user_msg.is_empty() {
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "Last user message: {}",
                            truncate(&info.last_user_msg, 180)
                        ))
                        .font(font_regular(11.8))
                        .color(MUTED),
                    )
                    .wrap(),
                );
            }
            ui.add_space(8.0);

            // Conflict state.
            if self.sess_from == self.sess_to {
                ui.horizontal_wrapped(|ui| {
                    let _ = pill_icon(ui, Icon::Info, "Same edition", BLUE);
                    ui.add(
                        egui::Label::new(
                            RichText::new("Copy clones the conversation under a new id; Move reassigns it to the chosen target account.")
                                .font(font_regular(12.0))
                                .color(TEXT_SOFT),
                        )
                        .wrap(),
                    );
                });
            } else if let Some(target) = &target_row {
                callout_frame(GOLD).show(ui, |ui| {
                    let policy = ["overwrite", "newer", "skip"][self.sess_conflict.min(2)];
                    let _ = pill_icon(ui, Icon::Warning, "Hard conflict", GOLD);
                    ui.add_space(3.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "The target edition already contains this exact Session ID (last active: {}). Conflict policy: {policy}.",
                                json_text(target, "last_activity_at")
                            ))
                            .font(font_regular(12.0))
                            .color(TEXT_SOFT),
                        )
                        .wrap(),
                    );
                });
            } else if let Some(clash) = &title_clash {
                callout_frame(GOLD).show(ui, |ui| {
                    let _ = pill_icon(ui, Icon::Warning, "Soft conflict", GOLD);
                    ui.add_space(3.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "The target edition already has a session with the identical title but a different ID ({}).",
                                short_id(&json_text(clash, "id"))
                            ))
                            .font(font_regular(12.0))
                            .color(TEXT_SOFT),
                        )
                        .wrap(),
                    );
                });
            } else {
                ui.horizontal_wrapped(|ui| {
                    let _ = pill_icon(ui, Icon::Check, "No conflict", GREEN);
                    ui.label(
                        RichText::new("No conflict detected in the target edition. Safe to migrate.")
                            .font(font_regular(12.0))
                            .color(TEXT_SOFT),
                    );
                });
            }
            ui.add_space(8.0);

            // Target account picker.
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("TARGET ACCOUNT (OPTIONAL)")
                        .font(font_xbold(10.5))
                        .color(MUTED),
                );
                let selected_text = if self.sess_target_uid.is_empty() {
                    "Auto (destination active account)".to_string()
                } else {
                    let email = self
                        .sess_targets
                        .iter()
                        .find(|a| a.uid == self.sess_target_uid)
                        .map(|a| account_display_name(&a.email, &a.uid))
                        .unwrap_or_else(|| self.sess_target_uid.clone());
                    format!("{} ({})", truncate(&email, 30), short_id(&self.sess_target_uid))
                };
                egui::ComboBox::from_id_salt("sess_target_uid")
                    .width(310.0)
                    .selected_text(selected_text)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.sess_target_uid,
                            String::new(),
                            "Auto (destination active account)",
                        );
                        for acc in &self.sess_targets {
                            let email = account_display_name(&acc.email, &acc.uid);
                            ui.selectable_value(
                                &mut self.sess_target_uid,
                                acc.uid.clone(),
                                format!("{} ({})", truncate(&email, 30), short_id(&acc.uid)),
                            );
                        }
                    });
            });
            ui.add_space(8.0);

            let busy = self.is_busy("session");
            if self.sess_confirm {
                let dry = self.sess_dry_run;
                callout_frame(if dry { BLUE } else { PURPLE }).show(ui, |ui| {
                    let title = if dry {
                        "Confirm Pre-check (Dry Run)"
                    } else {
                        "Confirm Session Migration"
                    };
                    ui.label(
                        RichText::new(title)
                            .font(font_xbold(13.5))
                            .color(if dry { BLUE } else { PURPLE }),
                    );
                    ui.add_space(2.0);
                    let mode = if self.sess_copy { "copy" } else { "move" };
                    let policy = ["overwrite", "newer", "skip"][self.sess_conflict.min(2)];
                    let target = if self.sess_target_uid.is_empty() {
                        "Auto (destination active account)".to_string()
                    } else {
                        short_id(&self.sess_target_uid)
                    };
                    let body = if dry {
                        format!(
                            "Pre-check session {} from {} to {} ({mode}, conflict: {policy}, target: {target}). This only validates the migration and writes nothing.",
                            short_id(&info.session_id),
                            self.sess_from.as_str(),
                            self.sess_to.as_str()
                        )
                    } else {
                        format!(
                            "Migrate session {} from {} to {} ({mode}, conflict: {policy}, target: {target}). A session backup is written first. Close WorkBuddy before confirming.",
                            short_id(&info.session_id),
                            self.sess_from.as_str(),
                            self.sess_to.as_str()
                        )
                    };
                    ui.add(
                        egui::Label::new(
                            RichText::new(body)
                                .font(font_regular(12.2))
                                .color(TEXT_SOFT),
                        )
                        .wrap(),
                    );
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        let label = if dry {
                            "Run Pre-check".to_string()
                        } else {
                            "Confirm Migrate".to_string()
                        };
                        if btn_icon(
                            ui,
                            if dry { Icon::Search } else { Icon::Session },
                            &label,
                            if dry { ButtonKind::Primary } else { ButtonKind::Danger },
                            !busy,
                        )
                        .clicked()
                        {
                            self.sess_confirm = false;
                            self.start_session_migration();
                        }
                        if btn(ui, "Cancel", ButtonKind::Secondary, true).clicked() {
                            self.sess_confirm = false;
                        }
                    });
                });
            } else {
                ui.horizontal_wrapped(|ui| {
                    if btn_small_icon(
                        ui,
                        Icon::Search,
                        "Pre-check (Dry Run)",
                        ButtonKind::Secondary,
                        !busy,
                    )
                    .clicked()
                    {
                        self.sess_dry_run = true;
                        self.sess_confirm = true;
                    }
                    if btn_icon(
                        ui,
                        Icon::Session,
                        if busy { "Migrating..." } else { "Migrate Selected Session" },
                        ButtonKind::Primary,
                        !busy,
                    )
                    .clicked()
                    {
                        self.sess_dry_run = false;
                        self.sess_confirm = true;
                    }
                });
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new("A session backup is written automatically before any change. Undo from the Backups & Rollback tab.")
                    .font(font_regular(11.5))
                    .color(MUTED),
            );
        });
    }
}
