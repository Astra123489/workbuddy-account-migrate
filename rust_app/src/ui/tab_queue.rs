//! Prompt Queue tab: queue prompts in Quest (not in WorkBuddy), send them one
//! at a time, resume through quota interruptions with the auto router, and
//! pause when the user cancels a running prompt.
//!
//! The prompt composer mirrors WorkBuddy's own composer: an ordered document of
//! text, attached files (text files, PNGs, ...) and quoted replies ("Add to
//! conversation").  Chips can be moved before/after neighbouring blocks and
//! removed, and are delivered to the client's composer in that same order.

use super::*;

fn queue_status_color(status: prompt_queue::ItemStatus) -> Color32 {
    match status {
        prompt_queue::ItemStatus::Pending => MUTED,
        prompt_queue::ItemStatus::InFlight => GOLD,
        prompt_queue::ItemStatus::Done => GREEN_LIGHT,
        prompt_queue::ItemStatus::Cancelled => BLUE,
        prompt_queue::ItemStatus::Failed => DANGER,
    }
}

enum ChipAction {
    Left(usize),
    Right(usize),
    Remove(usize),
}

#[derive(Clone, Copy)]
enum ChipGlyph {
    Left,
    Right,
    Remove,
}

/// Small painted control on a composer chip (chevron left / right, or cross).
fn chip_button(ui: &mut Ui, glyph: ChipGlyph, tip: &str, enabled: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(17.0, 17.0), egui::Sense::click());
    let hovered = enabled && resp.hovered();
    let color = if !enabled {
        NORI_TEXT_FAINT
    } else if hovered {
        TEXT
    } else {
        TEXT_SOFT
    };
    if hovered {
        ui.painter().rect_filled(
            rect,
            egui::CornerRadius::same(4),
            NORI_RAISED_HOVER,
        );
    }
    let c = rect.center();
    let w = 1.4;
    let stroke = egui::Stroke::new(w, color);
    match glyph {
        ChipGlyph::Left => {
            ui.painter().add(egui::Shape::line(
                vec![
                    egui::pos2(c.x + 2.5, c.y - 4.0),
                    egui::pos2(c.x - 2.0, c.y),
                    egui::pos2(c.x + 2.5, c.y + 4.0),
                ],
                stroke,
            ));
        }
        ChipGlyph::Right => {
            ui.painter().add(egui::Shape::line(
                vec![
                    egui::pos2(c.x - 2.5, c.y - 4.0),
                    egui::pos2(c.x + 2.0, c.y),
                    egui::pos2(c.x - 2.5, c.y + 4.0),
                ],
                stroke,
            ));
        }
        ChipGlyph::Remove => {
            let r = 3.4;
            ui.painter().add(egui::Shape::line(
                vec![
                    egui::pos2(c.x - r, c.y - r),
                    egui::pos2(c.x + r, c.y + r),
                ],
                stroke,
            ));
            ui.painter().add(egui::Shape::line(
                vec![
                    egui::pos2(c.x - r, c.y + r),
                    egui::pos2(c.x + r, c.y - r),
                ],
                stroke,
            ));
        }
    }
    let resp = resp.on_hover_text(tip);
    enabled && resp.clicked()
}

/// One composer chip (attachment or quoted reply) with reorder / remove controls.
fn queue_chip(
    ui: &mut Ui,
    seg: &prompt_queue::Segment,
    index: usize,
    total: usize,
) -> Option<ChipAction> {
    let (icon, accent) = match seg {
        prompt_queue::Segment::Attachment { mime, .. } => {
            if mime.starts_with("image/") {
                (Icon::Image, BLUE)
            } else {
                (Icon::File, GOLD)
            }
        }
        prompt_queue::Segment::Quote { .. } => (Icon::Quote, GREEN_LIGHT),
        prompt_queue::Segment::Text { .. } => return None,
    };
    let label = seg.chip_label();
    let tooltip = seg.chip_tooltip();
    let mut action = None;
    egui::Frame::new()
        .fill(NORI_RAISED)
        .stroke(egui::Stroke::new(1.0, NORI_BORDER))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(7, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let _ = icon_tile(ui, icon, accent, 17.0);
                ui.label(
                    RichText::new(truncate(&label, 34))
                        .font(font_bold(11.8))
                        .color(TEXT),
                )
                .on_hover_text(&tooltip);
                if chip_button(
                    ui,
                    ChipGlyph::Left,
                    "Move before the previous block",
                    index > 0,
                ) {
                    action = Some(ChipAction::Left(index));
                }
                if chip_button(
                    ui,
                    ChipGlyph::Right,
                    "Move after the next block",
                    index + 1 < total,
                ) {
                    action = Some(ChipAction::Right(index));
                }
                if chip_button(ui, ChipGlyph::Remove, "Remove", true) {
                    action = Some(ChipAction::Remove(index));
                }
            });
        });
    action
}

impl QuestApp {
    pub(super) fn queue_tab(&mut self, ui: &mut Ui) {
        let snap = self.queue.snapshot();
        let running = self.queue.is_running();
        let active = snap.active().cloned();
        let pending = snap.pending_count();
        let done = snap
            .items
            .iter()
            .filter(|i| i.status == prompt_queue::ItemStatus::Done)
            .count();
        let cancelled = snap
            .items
            .iter()
            .filter(|i| i.status == prompt_queue::ItemStatus::Cancelled)
            .count();
        let failed = snap
            .items
            .iter()
            .filter(|i| i.status == prompt_queue::ItemStatus::Failed)
            .count();
        let finished = done + cancelled + failed;

        let mut start_clicked = false;
        let mut pause_clicked = false;
        let mut resume_clicked = false;
        let mut stop_clicked = false;
        let mut add_clicked = false;
        let mut clear_clicked = false;
        let mut retry_id: Option<String> = None;
        let mut remove_id: Option<String> = None;
        let mut restart_clicked = false;
        let mut attach_clicked = false;
        let mut quote_clicked = false;
        let mut refresh_quotes = false;
        let mut close_quotes = false;
        let mut picked_quote: Option<usize> = None;

        tab_header(
            ui,
            Icon::ArrowRight,
            BLUE,
            "Prompt Queue",
            "Queue prompts in Quest instead of WorkBuddy: one prompt runs at a time, a quota interruption is resumed by the auto router, and the next prompt is sent only after the current one completes.",
            |ui| {
                let _ = pill(
                    ui,
                    if running {
                        "Queue running"
                    } else {
                        "Queue stopped"
                    },
                    if running { GREEN } else { MUTED },
                );
                if snap.paused {
                    let _ = pill(ui, "Paused", GOLD);
                }
                if active.is_some() {
                    let _ = pill(ui, "Prompt in flight", GOLD);
                }
            },
        );

        // ---------------------------------------------------------- controls
        card(ui, |ui| {
            card_header_row(
                ui,
                Icon::ArrowRight,
                BLUE,
                "Queue Control",
                "One prompt is in flight at a time. Success sends the next prompt; a quota interruption switches accounts and resumes the same prompt; cancelling in WorkBuddy pauses the queue.",
                |ui| {
                    if btn_icon(
                        ui,
                        Icon::Play,
                        if running { "Running..." } else { "Start Queue" },
                        ButtonKind::Primary,
                        !running && (pending > 0 || active.is_some()),
                    )
                    .clicked()
                    {
                        start_clicked = true;
                    }
                },
            );
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if running && !snap.paused {
                    if btn_small_icon(ui, Icon::Clock, "Pause", ButtonKind::Secondary, true)
                        .clicked()
                    {
                        pause_clicked = true;
                    }
                }
                if snap.paused {
                    if btn_small_icon(ui, Icon::Play, "Resume", ButtonKind::Primary, true)
                        .clicked()
                    {
                        resume_clicked = true;
                    }
                }
                if running {
                    if btn_small_icon(ui, Icon::Stop, "Stop Queue", ButtonKind::Danger, true)
                        .clicked()
                    {
                        stop_clicked = true;
                    }
                }
                if finished > 0 {
                    if btn_small_icon(
                        ui,
                        Icon::Trash,
                        "Clear finished",
                        ButtonKind::Secondary,
                        true,
                    )
                    .clicked()
                    {
                        clear_clicked = true;
                    }
                }
            });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Target conversation")
                        .font(font_xbold(10.5))
                        .color(MUTED),
                );
                if snap.session_id.is_empty() {
                    let _ = pill(ui, "Captured when the queue starts", MUTED);
                } else {
                    let custom = self.custom_dir_opt();
                    let ep =
                        paths::resolve_edition_with_custom(self.edition, custom.as_deref());
                    let title = session::fetch_session_row(&ep, &snap.session_id)
                        .map(|row| {
                            let custom_title = json_text(&row, "custom_title");
                            if custom_title.trim().is_empty() {
                                json_text(&row, "title")
                            } else {
                                custom_title
                            }
                        })
                        .unwrap_or_default();
                    let label = if title.trim().is_empty() {
                        format!("{} (untitled)", short_id(&snap.session_id))
                    } else {
                        format!(
                            "{} ({})",
                            truncate(title.trim(), 52),
                            short_id(&snap.session_id)
                        )
                    };
                    let _ = pill_icon(ui, Icon::Session, &label, BLUE);
                }
                let _ = pill(
                    ui,
                    &format!("Automation port {}", self.router_cfg.debug_port),
                    TEXT_SOFT,
                );
            });
            if snap.paused && !snap.pause_reason.trim().is_empty() {
                ui.add_space(6.0);
                callout_frame(GOLD).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let _ = pill_icon(ui, Icon::Warning, "Queue paused", GOLD);
                        ui.add(
                            egui::Label::new(
                                RichText::new(&snap.pause_reason)
                                    .font(font_regular(12.2))
                                    .color(TEXT),
                            )
                            .wrap(),
                        );
                    });
                });
            }
            if let Some(item) = &active {
                ui.add_space(6.0);
                inset_frame().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        let _ = pill_icon(ui, Icon::Bolt, "In flight", GOLD);
                        ui.label(
                            RichText::new(&item.id)
                                .font(font_mono(10.8))
                                .color(MUTED),
                        );
                        let flat = item.text.replace('\n', " ");
                        let preview = if flat.trim().is_empty() {
                            item.rich_summary()
                        } else {
                            truncate(&flat, 90)
                        };
                        ui.label(
                            RichText::new(preview)
                                .font(font_bold(12.2))
                                .color(TEXT),
                        );
                        let rich = item.rich_summary();
                        if !rich.is_empty() && !flat.trim().is_empty() {
                            let _ = pill(ui, &rich, BLUE);
                        }
                    });
                    if !item.note.is_empty() {
                        ui.label(
                            RichText::new(&item.note)
                                .font(font_regular(11.3))
                                .color(MUTED),
                        );
                    }
                });
            }
            ui.add_space(8.0);
            if self.queue_confirm_restart {
                callout_frame(DANGER).show(ui, |ui| {
                    ui.label(
                        RichText::new("Restart WorkBuddy with automation?")
                            .font(font_xbold(13.2))
                            .color(DANGER),
                    );
                    ui.add_space(2.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new("This closes WorkBuddy and reopens the queue's conversation with the debug port enabled so Quest can send queued prompts. Save your work first.")
                                .font(font_regular(12.2))
                                .color(TEXT_SOFT),
                        )
                        .wrap(),
                    );
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if btn_icon(
                            ui,
                            Icon::Refresh,
                            "Confirm: restart client with automation",
                            ButtonKind::Danger,
                            true,
                        )
                        .clicked()
                        {
                            restart_clicked = true;
                        }
                        if btn(ui, "Cancel", ButtonKind::Secondary, true).clicked() {
                            self.queue_confirm_restart = false;
                        }
                    });
                });
            } else {
                ui.horizontal_wrapped(|ui| {
                    if btn_small_icon(
                        ui,
                        Icon::Refresh,
                        "Restart client with automation",
                        ButtonKind::Secondary,
                        true,
                    )
                    .clicked()
                    {
                        self.queue_confirm_restart = true;
                    }
                    ui.label(
                        RichText::new("Only needed when WorkBuddy was not started with the debug port.")
                            .font(font_regular(11.3))
                            .color(MUTED),
                    );
                });
            }
        });
        ui.add_space(14.0);

        // -------------------------------------------------------- add prompt
        card(ui, |ui| {
            card_header(
                ui,
                Icon::Plus,
                BLUE,
                "Add a prompt",
                "Prompts stay in Quest's queue until the previous one completes. Text, attached files and quoted replies are placed into WorkBuddy's own composer in the order shown here.",
            );
            ui.add_space(6.0);

            let mut chip_actions: Vec<ChipAction> = Vec::new();
            let mut editor_focused = false;
            let total = self.queue_segments.len();
            let any_text = self.queue_segments.iter().any(
                |s| matches!(s, prompt_queue::Segment::Text { text } if !text.trim().is_empty()),
            );

            egui::Frame::new()
                .fill(NORI_FIELD)
                .stroke(egui::Stroke::new(1.0, NORI_MATTE_EDGE))
                .corner_radius(egui::CornerRadius::same(RADIUS_LG))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let mut i = 0usize;
                    while i < total {
                        if self.queue_segments[i].is_text() {
                            let is_last = i + 1 == total;
                            let hint = if !any_text && is_last {
                                "Type or paste the next prompt..."
                            } else {
                                ""
                            };
                            let text = match &mut self.queue_segments[i] {
                                prompt_queue::Segment::Text { text } => text,
                                _ => unreachable!(),
                            };
                            let edit = egui::TextEdit::multiline(text)
                                .desired_rows(1)
                                .desired_width(f32::INFINITY)
                                .frame(egui::Frame::NONE)
                                .hint_text(
                                    RichText::new(hint)
                                        .font(font_regular(12.5))
                                        .color(NORI_TEXT_MUTED),
                                )
                                .font(font_regular(12.5))
                                .text_color(TEXT);
                            let resp = ui.add(edit);
                            editor_focused |= resp.has_focus();
                            i += 1;
                        } else {
                            let start = i;
                            let mut end = i;
                            while end < total && !self.queue_segments[end].is_text() {
                                end += 1;
                            }
                            ui.add_space(2.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                                for idx in start..end {
                                    if let Some(action) =
                                        queue_chip(ui, &self.queue_segments[idx], idx, total)
                                    {
                                        chip_actions.push(action);
                                    }
                                }
                            });
                            ui.add_space(2.0);
                            i = end;
                        }
                    }
                });

            for action in chip_actions {
                match action {
                    ChipAction::Left(i) => {
                        if i > 0 && i < self.queue_segments.len() {
                            self.queue_segments.swap(i - 1, i);
                        }
                    }
                    ChipAction::Right(i) => {
                        if i + 1 < self.queue_segments.len() {
                            self.queue_segments.swap(i, i + 1);
                        }
                    }
                    ChipAction::Remove(i) => {
                        if i < self.queue_segments.len() {
                            self.queue_segments.remove(i);
                        }
                    }
                }
            }
            if !matches!(
                self.queue_segments.last(),
                Some(prompt_queue::Segment::Text { .. })
            ) {
                self.queue_segments
                    .push(prompt_queue::Segment::text(String::new()));
            }

            ui.add_space(8.0);
            let can_add = !self.normalized_queue_segments().is_empty();
            let has_content = any_text || total > 1;
            ui.horizontal_wrapped(|ui| {
                if btn_icon(
                    ui,
                    Icon::File,
                    if self.queue_files_picking {
                        "Choosing files..."
                    } else {
                        "Attach files"
                    },
                    ButtonKind::Secondary,
                    !self.queue_files_picking,
                )
                .on_hover_text("Attach text files, PNGs and other files (up to 25 MB each).")
                .clicked()
                {
                    attach_clicked = true;
                }
                if btn_icon(
                    ui,
                    Icon::Quote,
                    "Add to conversation",
                    ButtonKind::Secondary,
                    true,
                )
                .on_hover_text("Quote a reply from the open WorkBuddy chat, like WorkBuddy's own Add to conversation.")
                .clicked()
                {
                    quote_clicked = true;
                }
                if btn_icon(ui, Icon::Plus, "Add to queue", ButtonKind::Primary, can_add).clicked() {
                    add_clicked = true;
                }
                if btn_small(ui, "Clear", ButtonKind::Secondary, has_content).clicked() {
                    self.queue_segments = vec![prompt_queue::Segment::text(String::new())];
                }
                ui.label(
                    RichText::new("Ctrl+Enter also adds the prompt.")
                        .font(font_regular(11.3))
                        .color(MUTED),
                );
            });
            if editor_focused
                && ui.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::Enter))
                && can_add
            {
                add_clicked = true;
            }

            // ------------------------------------------- quote picker
            if self.queue_quote_open {
                ui.add_space(8.0);
                inset_frame().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        let _ = pill_icon(ui, Icon::Quote, "Add to conversation", GREEN_LIGHT);
                        ui.label(
                            RichText::new("Pick a reply rendered in the open WorkBuddy chat. It is quoted exactly like WorkBuddy's Add to conversation chip.")
                                .font(font_regular(11.3))
                                .color(MUTED),
                        );
                        if btn_small_icon(
                            ui,
                            Icon::Refresh,
                            "Refresh",
                            ButtonKind::Secondary,
                            !self.queue_quote_loading,
                        )
                        .clicked()
                        {
                            refresh_quotes = true;
                        }
                        if btn_small(ui, "Close", ButtonKind::Secondary, true).clicked() {
                            close_quotes = true;
                        }
                    });
                    ui.add_space(4.0);
                    if self.queue_quote_loading {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new("Reading the open conversation...")
                                    .font(font_regular(12.0))
                                    .color(MUTED),
                            );
                        });
                    } else if let Some(err) = &self.queue_quote_error {
                        callout_frame(GOLD).show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(err)
                                        .font(font_regular(12.0))
                                        .color(TEXT),
                                )
                                .wrap(),
                            );
                        });
                    } else if self.queue_quote_msgs.is_empty() {
                        ui.label(
                            RichText::new("No rendered replies found. Scroll the reply you want into view in WorkBuddy, then press Refresh.")
                                .font(font_regular(12.0))
                                .color(MUTED),
                        );
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("queue_quote_list")
                            .max_height(240.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for (idx, msg) in self.queue_quote_msgs.iter().enumerate() {
                                    ui.horizontal(|ui| {
                                        if btn_small(ui, "Add", ButtonKind::Secondary, true)
                                            .clicked()
                                        {
                                            picked_quote = Some(idx);
                                        }
                                        let _ = pill(ui, &short_id(&msg.message_id), MUTED);
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(truncate(
                                                    msg.preview.trim(),
                                                    120,
                                                ))
                                                .font(font_regular(12.0))
                                                .color(TEXT),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(truncate(&msg.text, 500));
                                    });
                                    ui.separator();
                                }
                            });
                    }
                });
            }
        });
        ui.add_space(14.0);

        // -------------------------------------------------------- queue list
        card(ui, |ui| {
            let inflight = if active.is_some() { 1 } else { 0 };
            card_header_row(
                ui,
                Icon::Tasks,
                BLUE,
                "Queued Prompts",
                &format!(
                    "{pending} pending · {inflight} in flight · {done} done · {cancelled} cancelled · {failed} failed"
                ),
                |_ui| {},
            );
            ui.add_space(6.0);
            if snap.items.is_empty() {
                empty_state(
                    ui,
                    Icon::ArrowRight,
                    BLUE,
                    "No prompts queued yet",
                    "Add a prompt above, open the conversation you want to drive in WorkBuddy, then press Start Queue.",
                );
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("queue_list_scroll")
                    .max_height(360.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for item in &snap.items {
                            let color = queue_status_color(item.status);
                            inset_frame().show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal_wrapped(|ui| {
                                    let _ = pill(ui, item.status.label(), color);
                                    if item.status == prompt_queue::ItemStatus::InFlight {
                                        let _ = pill(ui, "Active", GOLD);
                                    }
                                    ui.label(
                                        RichText::new(&item.id)
                                            .font(font_mono(10.8))
                                            .color(MUTED),
                                    );
                                    let rich = item.rich_summary();
                                    if !rich.is_empty() {
                                        let _ = pill(ui, &rich, BLUE);
                                    }
                                    if item.status == prompt_queue::ItemStatus::Pending
                                        && btn_small_icon(
                                            ui,
                                            Icon::Trash,
                                            "Remove",
                                            ButtonKind::Secondary,
                                            true,
                                        )
                                        .clicked()
                                    {
                                        remove_id = Some(item.id.clone());
                                    }
                                    if matches!(
                                        item.status,
                                        prompt_queue::ItemStatus::Cancelled
                                            | prompt_queue::ItemStatus::Failed
                                    ) && btn_small_icon(
                                        ui,
                                        Icon::Refresh,
                                        "Retry",
                                        ButtonKind::Secondary,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        retry_id = Some(item.id.clone());
                                    }
                                });
                                ui.add_space(2.0);
                                let flat = item.text.replace('\n', " ");
                                let preview = if flat.trim().is_empty() {
                                    item.rich_summary()
                                } else {
                                    truncate(&flat, 220)
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(preview)
                                            .font(font_regular(12.3))
                                            .color(TEXT),
                                    )
                                    .wrap(),
                                )
                                .on_hover_text(&item.text);
                                if !item.note.is_empty() {
                                    ui.label(
                                        RichText::new(&item.note)
                                            .font(font_regular(11.2))
                                            .color(MUTED),
                                    );
                                }
                            });
                            ui.add_space(4.0);
                        }
                    });
            }
        });

        // ----------------------------------------------------------- actions
        if attach_clicked {
            self.pick_queue_files();
        }
        if quote_clicked {
            self.queue_quote_open = true;
            self.refresh_queue_quotes();
        }
        if refresh_quotes {
            self.refresh_queue_quotes();
        }
        if close_quotes {
            self.queue_quote_open = false;
        }
        if let Some(idx) = picked_quote {
            if let Some(msg) = self.queue_quote_msgs.get(idx).cloned() {
                self.add_queue_quote(&msg);
            }
        }
        if add_clicked {
            self.add_queue_prompt();
        }
        if start_clicked {
            self.start_queue();
        }
        if pause_clicked {
            self.pause_queue();
        }
        if resume_clicked {
            self.resume_queue();
        }
        if stop_clicked {
            self.stop_queue();
        }
        if clear_clicked {
            let removed_segments: Vec<prompt_queue::Segment> = self
                .queue
                .snapshot()
                .items
                .iter()
                .filter(|i| {
                    !matches!(
                        i.status,
                        prompt_queue::ItemStatus::Pending | prompt_queue::ItemStatus::InFlight
                    )
                })
                .flat_map(|i| i.parts())
                .collect();
            let mut removed = 0usize;
            self.queue.update(|s| {
                removed = s.clear_finished();
            });
            if removed > 0 {
                prompt_queue::remove_attachment_copies(&removed_segments);
                self.push_log(format!("Removed {removed} finished prompt(s) from the queue."));
            }
        }
        if let Some(id) = retry_id {
            self.queue.update(|s| {
                s.retry_item(&id);
            });
            self.push_log(format!("Prompt {id} queued again."));
        }
        if let Some(id) = remove_id {
            let removed_segments: Vec<prompt_queue::Segment> = self
                .queue
                .snapshot()
                .items
                .iter()
                .find(|i| i.id == id)
                .map(|i| i.parts())
                .unwrap_or_default();
            let mut removed = false;
            self.queue.update(|s| {
                removed = s.remove_pending(&id);
            });
            if removed {
                prompt_queue::remove_attachment_copies(&removed_segments);
                self.push_log(format!("Prompt {id} removed from the queue."));
            }
        }
        if restart_clicked {
            self.restart_client_with_automation();
        }
    }
}
