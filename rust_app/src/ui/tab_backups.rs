//! Backup Vault tab: inspect every account / session backup across editions
//! and roll back precisely or fully after an inline confirmation.

use super::*;
use eframe::egui::Sense;

impl QuestApp {
    pub(super) fn backups_tab(&mut self, ui: &mut Ui) {
        let mut refresh_clicked = false;
        tab_header(
            ui,
            Icon::Backups,
            ORANGE,
            "Backup Vault",
            "Inspect every safety backup created by account merges, session migrations and router handoffs, then roll back to a restore point.",
            |ui| {
                let busy = self.is_busy("backups");
                if btn_icon(
                    ui,
                    Icon::Refresh,
                    if busy { "Loading..." } else { "Refresh Backups" },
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
            self.refresh_backups();
        }

        let rows = self.backups.clone();
        let mut select_tag: Option<String> = None;
        card(ui, |ui| {
            card_header_row(
                ui,
                Icon::Backups,
                ORANGE,
                "Restore Points",
                &format!("{} backup(s) found across both editions", rows.len()),
                |ui| {
                    let _ = pill_icon(ui, Icon::Lock, "Local only", MUTED);
                },
            );
            ui.add_space(6.0);
            if !self.backups_loaded {
                if self.is_busy("backups") {
                    empty_state(
                        ui,
                        Icon::Backups,
                        ORANGE,
                        "Loading backups...",
                        "Scanning the migrate_backups folders of both WorkBuddy editions.",
                    );
                } else {
                    empty_state(
                        ui,
                        Icon::Backups,
                        ORANGE,
                        "Backups not loaded yet",
                        "Click Refresh Backups to scan the restore points.",
                    );
                }
            } else if rows.is_empty() {
                empty_state(
                    ui,
                    Icon::Backups,
                    ORANGE,
                    "No backups found",
                    "A backup is created automatically before merges, session migrations, task restores and router handoffs. Nothing to roll back yet.",
                );
            } else {
                table_viewport(ui, "backups_table_scroll", rows.len(), 300.0, |ui| {
                        egui::Grid::new("wb_backups_grid")
                            .num_columns(7)
                            .spacing([8.0, 7.0])
                            .striped(true)
                            .show(ui, |ui| {
                                for h in [
                                    "BACKUP TAG",
                                    "EDITION",
                                    "CREATED",
                                    "KIND",
                                    "ACCOUNT FLOW",
                                    "SESSION",
                                    "CONTENTS",
                                ] {
                                    ui.label(RichText::new(h).font(font_xbold(10.5)).color(MUTED));
                                }
                                ui.end_row();
                                for row in &rows {
                                    let selected =
                                        self.backup_selected.as_deref() == Some(row.tag.as_str());
                                    let edition = self.edition_for_backup(row);
                                    let prefix = if selected { "> " } else { "" };
                                    let resp = ui
                                        .add(
                                            egui::Label::new(
                                                RichText::new(format!(
                                                    "{prefix}{}",
                                                    truncate(&row.tag, 24)
                                                ))
                                                .font(font_mono(10.4))
                                                .color(if selected { ORANGE } else { TEXT }),
                                            )
                                            .sense(Sense::click()),
                                        )
                                        .on_hover_text(&row.tag);
                                    if resp.clicked() {
                                        select_tag = Some(row.tag.clone());
                                    }
                                    let edition_color = match edition {
                                        Edition::Intl => BLUE,
                                        Edition::Domestic => PURPLE,
                                    };
                                    let _ = pill(
                                        ui,
                                        match edition {
                                            Edition::Intl => "INTL",
                                            Edition::Domestic => "DOMESTIC",
                                        },
                                        edition_color,
                                    );
                                    ui.label(
                                        RichText::new(if row.created_at.is_empty() {
                                            "-".to_string()
                                        } else {
                                            row.created_at.chars().take(19).collect::<String>().replace('T', " ")
                                        })
                                        .font(font_regular(11.2))
                                        .color(MUTED),
                                    )
                                    .on_hover_text(if row.created_at.is_empty() {
                                        "No timestamp".to_string()
                                    } else {
                                        row.created_at.clone()
                                    });
                                    let kind_color = if row.kind.starts_with("session") {
                                        BLUE
                                    } else {
                                        GREEN_LIGHT
                                    };
                                    let kind_short = if row.kind.starts_with("session") {
                                        "Session"
                                    } else {
                                        "Merge"
                                    };
                                    let kind_full = if row.kind_label.is_empty() {
                                        kind_short.to_string()
                                    } else {
                                        row.kind_label.clone()
                                    };
                                    let kind_resp = pill(ui, kind_short, kind_color);
                                    kind_resp.on_hover_text(kind_full);
                                    let from = if row.source_email.is_empty() {
                                        short_id(&row.source_uid)
                                    } else {
                                        truncate(&row.source_email, 14)
                                    };
                                    let to = if row.target_email.is_empty() {
                                        short_id(&row.target_uid)
                                    } else {
                                        truncate(&row.target_email, 14)
                                    };
                                    let flow = if row.source_uid.is_empty() && row.target_uid.is_empty() {
                                        "-".to_string()
                                    } else {
                                        format!("{from} -> {to}")
                                    };
                                    ui.label(
                                        RichText::new(&flow)
                                            .font(font_bold(11.2))
                                            .color(TEXT_SOFT),
                                    )
                                    .on_hover_text(format!(
                                        "{} -> {}",
                                        if row.source_email.is_empty() { &row.source_uid } else { &row.source_email },
                                        if row.target_email.is_empty() { &row.target_uid } else { &row.target_email }
                                    ));
                                    ui.label(
                                        RichText::new(if row.session_id.is_empty() {
                                            "-".to_string()
                                        } else {
                                            short_id(&row.session_id)
                                        })
                                        .font(font_mono(10.4))
                                        .color(MUTED),
                                    )
                                    .on_hover_text(&row.session_id);
                                    let mut parts: Vec<&str> = Vec::new();
                                    if row.has_db {
                                        parts.push("DB");
                                    }
                                    if row.has_mem {
                                        parts.push("MEM");
                                    }
                                    if row.has_conn {
                                        parts.push("CONN");
                                    }
                                    if row.has_edge {
                                        parts.push("EDGE");
                                    }
                                    ui.label(
                                        RichText::new(if parts.is_empty() {
                                            "-".to_string()
                                        } else {
                                            parts.join(" ")
                                        })
                                        .font(font_mono(10.4))
                                        .color(MUTED),
                                    );
                                    ui.end_row();
                                }
                            });
                });
            }
        });
        if let Some(tag) = select_tag {
            self.backup_selected = Some(tag);
            self.confirm_rollback = false;
        }
        ui.add_space(14.0);

        // ------------------------------------------------------ selected backup
        let Some(row) = rows
            .iter()
            .find(|b| Some(&b.tag) == self.backup_selected.as_ref())
            .cloned()
        else {
            card(ui, |ui| {
                card_header(
                    ui,
                    Icon::Target,
                    ORANGE,
                    "Selected Backup",
                    "Pick a restore point above to inspect it and roll back.",
                );
                ui.add_space(6.0);
                empty_state(
                    ui,
                    Icon::Target,
                    ORANGE,
                    "No backup selected",
                    "Select a backup row above to see its tag, path, account flow and rollback options.",
                );
            });
            return;
        };

        let is_session = row.kind.starts_with("session");
        let rollback_busy = self.is_busy("rollback");
        let edition = self.edition_for_backup(&row);
        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let _ = icon_tile(ui, Icon::Backups, ORANGE, 34.0);
                ui.label(
                    RichText::new("Selected Backup")
                        .font(font_xbold(17.0))
                        .color(TEXT),
                );
                let _ = pill(
                    ui,
                    if row.kind_label.is_empty() {
                        &row.kind
                    } else {
                        &row.kind_label
                    },
                    GREEN_LIGHT,
                );
                if is_session {
                    let _ = pill_icon(ui, Icon::Session, "Session backup", BLUE);
                } else {
                    let _ = pill_icon(ui, Icon::Key, "Account backup", GOLD);
                }
                let _ = pill(
                    ui,
                    match edition {
                        Edition::Intl => "INTL",
                        Edition::Domestic => "DOMESTIC",
                    },
                    ORANGE,
                );
            });
            ui.add_space(6.0);
            inset_frame().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("TAG").font(font_xbold(10.5)).color(MUTED));
                    ui.label(
                        RichText::new(&row.tag)
                            .font(font_mono(11.2))
                            .color(TEXT),
                    );
                });
                ui.add_space(3.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(&row.path)
                            .font(font_mono(10.8))
                            .color(MUTED),
                    )
                    .wrap(),
                );
                ui.add_space(6.0);
                egui::Grid::new("wb_backup_detail_grid")
                    .num_columns(4)
                    .spacing([18.0, 6.0])
                    .show(ui, |ui| {
                        let field = |ui: &mut Ui, label: &str| {
                            ui.label(RichText::new(label).font(font_xbold(10.5)).color(MUTED));
                        };
                        field(ui, "CREATED");
                        ui.label(
                            RichText::new(if row.created_at.is_empty() {
                                "-"
                            } else {
                                &row.created_at
                            })
                            .font(font_regular(12.0))
                            .color(TEXT),
                        );
                        field(ui, "ACCOUNT FLOW");
                        ui.label(
                            RichText::new(format!(
                                "{}  ->  {}",
                                if row.source_email.is_empty() {
                                    if row.source_uid.is_empty() { "-".to_string() } else { row.source_uid.clone() }
                                } else {
                                    format!("{} ({})", row.source_email, short_id(&row.source_uid))
                                },
                                if row.target_email.is_empty() {
                                    if row.target_uid.is_empty() { "-".to_string() } else { row.target_uid.clone() }
                                } else {
                                    format!("{} ({})", row.target_email, short_id(&row.target_uid))
                                }
                            ))
                            .font(font_bold(12.0))
                            .color(TEXT_SOFT),
                        );
                        ui.end_row();

                        field(ui, "SESSION");
                        ui.label(
                            RichText::new(if row.session_id.is_empty() {
                                "-".to_string()
                            } else {
                                row.session_id.clone()
                            })
                            .font(font_mono(11.0))
                            .color(TEXT_SOFT),
                        );
                        field(ui, "CONTENTS");
                        let mut parts: Vec<String> = Vec::new();
                        if row.has_db {
                            parts.push("database snapshot".to_string());
                        }
                        if row.has_mem {
                            parts.push("memory".to_string());
                        }
                        if row.has_conn {
                            parts.push("connectors".to_string());
                        }
                        if row.has_edge {
                            parts.push("EdgeSync mapping".to_string());
                        }
                        ui.label(
                            RichText::new(if parts.is_empty() {
                                "No file flags recorded".to_string()
                            } else {
                                parts.join(", ")
                            })
                            .font(font_regular(12.0))
                            .color(TEXT_SOFT),
                        );
                        ui.end_row();
                    });
            });
            ui.add_space(8.0);

            if is_session {
                let _ = check_row(
                    ui,
                    &mut self.rollback_full,
                    "Full rollback (also restore the database snapshot and delete later copies)",
                );
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(
                        RichText::new("Precise rollback (default) reverts only the files touched by this session migration. Full rollback restores the entire database snapshot.")
                            .font(font_regular(11.5))
                            .color(MUTED),
                    )
                    .wrap(),
                );
            } else {
                ui.add(
                    egui::Label::new(
                        RichText::new("Account rollback restores the database, memory, connectors and EdgeSync mapping from the backup and verifies the target account.")
                            .font(font_regular(11.8))
                            .color(MUTED),
                    )
                    .wrap(),
                );
            }
            ui.add_space(8.0);

            if self.confirm_rollback {
                callout_frame(DANGER).show(ui, |ui| {
                    ui.label(
                        RichText::new("Confirm Rollback")
                            .font(font_xbold(13.5))
                            .color(DANGER),
                    );
                    ui.add_space(2.0);
                    let scope = if is_session {
                        if self.rollback_full {
                            "Full rollback restores the whole database snapshot for this session backup and removes later copies."
                        } else {
                            "Precise rollback reverts only the files touched by this session migration."
                        }
                    } else {
                        "Account rollback restores the database, memory, connectors and EdgeSync mapping from this backup."
                    };
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "Roll back to {} ({})? {} Close WorkBuddy before confirming. The backup itself is kept.",
                                truncate(&row.tag, 42),
                                if is_session {
                                    if self.rollback_full { "full" } else { "precise" }
                                } else {
                                    "account"
                                },
                                scope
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
                            Icon::Backups,
                            &format!("Confirm Rollback: {}", truncate(&row.tag, 30)),
                            ButtonKind::Danger,
                            !rollback_busy,
                        )
                        .clicked()
                        {
                            self.confirm_rollback = false;
                            self.rollback_selected();
                        }
                        if btn(ui, "Cancel", ButtonKind::Secondary, true).clicked() {
                            self.confirm_rollback = false;
                        }
                    });
                });
            } else {
                ui.horizontal_wrapped(|ui| {
                    if btn_icon(
                        ui,
                        Icon::Backups,
                        if rollback_busy {
                            "Rolling back..."
                        } else {
                            "Rollback to Selected Backup"
                        },
                        ButtonKind::Danger,
                        !rollback_busy,
                    )
                    .clicked()
                    {
                        self.confirm_rollback = true;
                    }
                    ui.label(
                        RichText::new("Backups are never deleted by a rollback.")
                            .font(font_regular(11.5))
                            .color(MUTED),
                    );
                });
            }
        });
    }
}
