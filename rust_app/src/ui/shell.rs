//! Application shell: top HUD, quest sidebar, content area, quest log dock,
//! toasts, keyboard shortcuts and the close guard.

use super::*;
use eframe::egui::{
    Align, Align2, CornerRadius, Layout, Margin, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2,
};

fn section_label(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).font(font_xbold(11.5)).color(MUTED));
    ui.add_space(3.0);
}

/// One connected lesson node in the quest path sidebar.
fn quest_nav_node(ui: &mut Ui, tab: Tab, selected: bool, is_last: bool) -> bool {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 32.0), Sense::click());
    let hover = resp.hovered();
    let clicked = resp.clicked();
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let radius = CornerRadius::same(13);
        if selected {
            painter.rect_filled(rect, radius, GREEN_TINT);
            painter.rect_stroke(
                rect,
                radius,
                Stroke::new(2.0, GREEN),
                StrokeKind::Inside,
            );
        } else if hover {
            painter.rect_filled(rect, radius, CARD_HI);
            painter.rect_stroke(
                rect,
                radius,
                Stroke::new(2.0, BORDER_HI),
                StrokeKind::Inside,
            );
        }
        if resp.has_focus() {
            painter.rect_stroke(
                rect.expand(2.0),
                CornerRadius::same(15),
                Stroke::new(2.0, GREEN_LIGHT),
                StrokeKind::Outside,
            );
        }
        let tile = Rect::from_center_size(
            Pos2::new(rect.left() + 17.0, rect.center().y),
            Vec2::splat(24.0),
        );
        paint_icon_tile(painter, tile, tab.icon(), tab.accent());
        let text_color = if selected {
            TEXT
        } else if hover {
            TEXT
        } else {
            TEXT_SOFT
        };
        painter.text(
            Pos2::new(rect.left() + 37.0, rect.center().y),
            Align2::LEFT_CENTER,
            tab.long_label(),
            font_xbold(12.2),
            text_color,
        );
        if selected {
            let arrow = Rect::from_center_size(
                Pos2::new(rect.right() - 14.0, rect.center().y),
                Vec2::splat(13.0),
            );
            draw_icon(painter, arrow, Icon::ArrowRight, GREEN_LIGHT);
        }
        if !is_last {
            let spacing = ui.spacing().item_spacing.y;
            let x = rect.left() + 17.0;
            painter.line_segment(
                [
                    Pos2::new(x, rect.top() + 28.0),
                    Pos2::new(x, rect.bottom() + spacing + 4.0),
                ],
                Stroke::new(2.0, BORDER_HI),
            );
        }
    }
    resp.on_hover_text(format!("Open {}", tab.long_label()));
    clicked
}

impl QuestApp {
    // ------------------------------------------------------------- top HUD
    fn top_hud(&mut self, root: &mut Ui) {
        egui::Panel::top("wb_top_hud")
            .resizable(false)
            .exact_size(72.0)
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(Margin::symmetric(18, 10)),
            )
            .show(root, |ui| {
                ui.horizontal(|ui| {
                    let _ = brand_logo(ui, 36.0);
                    ui.add_space(2.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(
                            RichText::new("WorkBuddy Quest")
                                .font(font_black(20.0))
                                .color(TEXT),
                        );
                        ui.label(
                            RichText::new("MIGRATE / ROUTE / CONQUER")
                                .font(font_xbold(9.5))
                                .color(GREEN),
                        );
                    });
                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(4.0);
                    let streak = self.usage_streak();
                    let _ = pill_icon(
                        ui,
                        Icon::Flame,
                        &format!("{streak} day streak"),
                        ORANGE,
                    );
                    ui.add_space(2.0);
                    let level = self.current_level();
                    let in_level = self.xp_in_level();
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        ui.horizontal(|ui| {
                            let _ = pill_solid(ui, &format!("Level {level}"), GOLD);
                            ui.label(
                                RichText::new(format!("{in_level} / 100 XP"))
                                    .font(font_bold(10.5))
                                    .color(TEXT_SOFT),
                            );
                        });
                        progress_bar(
                            ui,
                            "hud_xp",
                            in_level as f32 / 100.0,
                            GOLD,
                            166.0,
                            10.0,
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (status, color) = if !self.process_checked {
                            ("Client unknown", MUTED)
                        } else if self.process_running {
                            ("Client running", GREEN)
                        } else {
                            ("Client offline", MUTED)
                        };
                        let _ = pill_icon(ui, Icon::Power, status, color);
                        if self.update_busy {
                            let _ = pill_icon(ui, Icon::Download, "Updating...", GOLD)
                                .on_hover_text(&self.update_status);
                        } else if let Some(info) = self.update_info.clone() {
                            let resp = pill_icon(
                                ui,
                                Icon::Download,
                                &format!("Update {}", info.latest_version),
                                GOLD,
                            )
                            .on_hover_text("Open About to install the update");
                            if resp.clicked() {
                                self.open_about();
                            }
                        }
                        if self.monitor_running {
                            let _ = pill_icon(ui, Icon::Router, "Monitor on", BLUE);
                        }
                        if let Some(label) = self.busy_label() {
                            let _ = pill_icon(ui, Icon::Refresh, label, GOLD);
                        }
                    });
                });
                // Hairline between the HUD and the content below.
                let clip = ui.clip_rect();
                ui.painter().hline(
                    clip.x_range(),
                    clip.bottom() - 1.0,
                    Stroke::new(2.0, BORDER),
                );
            });
    }

    // -------------------------------------------------------------- sidebar
    fn sidebar(&mut self, root: &mut Ui) {
        egui::Panel::left("wb_sidebar")
            .resizable(false)
            .exact_size(240.0)
            .frame(
                egui::Frame::new()
                    .fill(SIDEBAR)
                    .inner_margin(Margin::symmetric(14, 7)),
            )
            .show(root, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("sidebar_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        self.sidebar_data_source(ui);
                        ui.add_space(2.0);
                        self.sidebar_quest_path(ui);
                        ui.add_space(2.0);
                        self.sidebar_powerups(ui);
                        ui.add_space(2.0);
                        self.sidebar_process_card(ui);
                    });
                let clip = ui.clip_rect();
                ui.painter().vline(
                    clip.right() - 1.0,
                    clip.y_range(),
                    Stroke::new(2.0, BORDER),
                );
            });
    }

    fn sidebar_data_source(&mut self, ui: &mut Ui) {
        section_label(ui, "Data Source");
        inset_frame().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let intl = self.edition == Edition::Intl;
            if let Some(index) = segmented(
                ui,
                "sidebar_edition",
                &[("INTL", intl), ("DOMESTIC", !intl)],
                false,
            ) {
                let ed = if index == 0 {
                    Edition::Intl
                } else {
                    Edition::Domestic
                };
                self.change_edition(ed);
            }
            ui.add_space(2.0);
            if check_row(ui, &mut self.use_custom, "Custom directory") {
                self.on_edition_path_changed();
            }
            if self.use_custom {
                let avail = ui.available_width();
                let input_w = (avail - 68.0).max(52.0);
                let mut enter_pressed = false;
                ui.horizontal(|ui| {
                    let resp = text_input(ui, &mut self.custom_dir, "Folder path", input_w);
                    if resp.changed() {
                        self.custom_dirty = true;
                    }
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        enter_pressed = true;
                    }
                    let browse = btn_width(
                        ui,
                        Some(Icon::Folder),
                        "",
                        ButtonKind::Secondary,
                        ButtonSize::Small,
                        !self.folder_picking,
                        34.0,
                    )
                    .on_hover_text("Browse for a WorkBuddy data directory");
                    if browse.clicked() {
                        self.pick_custom_dir();
                    }
                });
                if enter_pressed && self.custom_dirty {
                    self.on_edition_path_changed();
                }
                if self.custom_dirty {
                    if btn_small(ui, "Apply path", ButtonKind::Primary, true).clicked() {
                        self.on_edition_path_changed();
                    }
                }
            }
        });
    }

    fn sidebar_quest_path(&mut self, ui: &mut Ui) {
        section_label(ui, "Quest Path");
        let tabs = Tab::ALL;
        let last_index = tabs.len().saturating_sub(1);
        ui.spacing_mut().item_spacing.y = 3.0;
        for (index, tab) in tabs.iter().enumerate() {
            let selected = self.tab == *tab;
            if quest_nav_node(ui, *tab, selected, index == last_index) && !selected {
                self.tab = *tab;
                self.on_tab_opened(*tab);
            }
        }
        ui.spacing_mut().item_spacing.y = 8.0;
    }

    fn sidebar_powerups(&mut self, ui: &mut Ui) {
        section_label(ui, "Power-ups");
        let grid_w = ui.available_width();
        let btn_w = ((grid_w - 8.0) / 2.0).floor().max(72.0);
        egui::Grid::new("sidebar_power_grid")
            .num_columns(2)
            .spacing([8.0, 7.0])
            .show(ui, |ui| {
                let refresh = btn_width(
                    ui,
                    Some(Icon::Refresh),
                    "Refresh All",
                    ButtonKind::Secondary,
                    ButtonSize::Tiny,
                    true,
                    btn_w,
                )
                .on_hover_text("Refresh all data (F5)");
                if refresh.clicked() {
                    self.refresh_all();
                }
                let switch = btn_width(
                    ui,
                    Some(Icon::Key),
                    "Switch",
                    ButtonKind::Secondary,
                    ButtonSize::Tiny,
                    !self.is_busy("switch"),
                    btn_w,
                )
                .on_hover_text("Quick switch account");
                if switch.clicked() {
                    self.open_quick_switch();
                }
                ui.end_row();

                let guide = btn_width(
                    ui,
                    Some(Icon::Book),
                    "Guide",
                    ButtonKind::Secondary,
                    ButtonSize::Tiny,
                    true,
                    btn_w,
                )
                .on_hover_text("Migration guide & troubleshooting");
                if guide.clicked() {
                    self.open_guide();
                }
                let about = btn_width(
                    ui,
                    Some(Icon::Info),
                    "About",
                    ButtonKind::Secondary,
                    ButtonSize::Tiny,
                    true,
                    btn_w,
                )
                .on_hover_text("About WorkBuddy Quest");
                if about.clicked() {
                    self.open_about();
                }
                ui.end_row();

                let updates = btn_width(
                    ui,
                    Some(Icon::Download),
                    "Updates",
                    ButtonKind::Secondary,
                    ButtonSize::Tiny,
                    true,
                    btn_w,
                )
                .on_hover_text("Check GitHub Releases for updates");
                if updates.clicked() {
                    self.open_about();
                    self.start_update_check(true);
                }
                ui.label(
                    RichText::new(format!("v{}", crate::update::CURRENT_VERSION))
                        .font(font_mono(10.0))
                        .color(MUTED),
                );
                ui.end_row();
            });
    }

    fn sidebar_process_card(&mut self, ui: &mut Ui) {
        inset_frame().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("WorkBuddy")
                        .font(font_xbold(12.4))
                        .color(TEXT),
                )
                .on_hover_text("WorkBuddy Client");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (label, color) = if !self.process_checked {
                        ("Unknown".to_string(), MUTED)
                    } else if self.process_running {
                        (
                            if self.process_count > 0 {
                                format!("Running ({})", self.process_count)
                            } else {
                                "Running".to_string()
                            },
                            GREEN,
                        )
                    } else {
                        ("Stopped".to_string(), MUTED)
                    };
                    let pill_resp = pill(ui, &label, color);
                    if self.process_running && !self.process_names.is_empty() {
                        pill_resp.on_hover_text(format!(
                            "{} process(es) running:\n{}",
                            self.process_count,
                            self.process_names.join("\n")
                        ));
                    }
                });
            });

            let proc_busy = self.is_busy("process_launch")
                || self.is_busy("process_restart")
                || self.is_busy("process_kill");

            if self.confirm_kill {
                ui.label(
                    RichText::new("Close WorkBuddy now? Unsaved replies may be interrupted.")
                        .font(font_bold(11.0))
                        .color(GOLD),
                );
                ui.horizontal(|ui| {
                    if btn_small(ui, "Confirm Close", ButtonKind::Danger, !proc_busy).clicked() {
                        self.close_workbuddy();
                    }
                    if btn_small(ui, "Cancel", ButtonKind::Secondary, true).clicked() {
                        self.confirm_kill = false;
                    }
                });
                return;
            }
            if self.confirm_restart {
                ui.label(
                    RichText::new("Restart WorkBuddy? The client closes and launches again.")
                        .font(font_bold(11.0))
                        .color(GOLD),
                );
                ui.horizontal(|ui| {
                    if btn_small(ui, "Confirm Restart", ButtonKind::Gold, !proc_busy).clicked() {
                        self.restart_workbuddy();
                    }
                    if btn_small(ui, "Cancel", ButtonKind::Secondary, true).clicked() {
                        self.confirm_restart = false;
                    }
                });
                return;
            }

            let bw = ((ui.available_width() - 7.0) / 2.0).floor().max(64.0);
            egui::Grid::new("client_actions_grid")
                .num_columns(2)
                .spacing([7.0, 5.0])
                .show(ui, |ui| {
                    let launch_enabled = !self.process_running && !proc_busy;
                    if btn_width(
                        ui,
                        Some(Icon::Play),
                        "Launch",
                        ButtonKind::Primary,
                        ButtonSize::Tiny,
                        launch_enabled,
                        bw,
                    )
                    .clicked()
                    {
                        self.launch_workbuddy();
                    }
                    let restart_enabled = !proc_busy;
                    if btn_width(
                        ui,
                        Some(Icon::Refresh),
                        "Restart",
                        ButtonKind::Secondary,
                        ButtonSize::Tiny,
                        restart_enabled,
                        bw,
                    )
                    .clicked()
                    {
                        self.confirm_restart = true;
                    }
                    ui.end_row();

                    let close_enabled = self.process_running && !proc_busy;
                    if btn_width(
                        ui,
                        Some(Icon::Close),
                        "Close",
                        ButtonKind::Danger,
                        ButtonSize::Tiny,
                        close_enabled,
                        bw,
                    )
                    .clicked()
                    {
                        self.confirm_kill = true;
                    }
                    if btn_width(
                        ui,
                        Some(Icon::Search),
                        "Check",
                        ButtonKind::Secondary,
                        ButtonSize::Tiny,
                        true,
                        bw,
                    )
                    .clicked()
                    {
                        self.last_process_check = Instant::now();
                        self.poll_processes();
                        let line = if !self.process_checked {
                            "Could not inspect WorkBuddy processes."
                        } else if self.process_running {
                            "WorkBuddy client is running."
                        } else {
                            "WorkBuddy client is not running."
                        };
                        self.push_log(line);
                    }
                    ui.end_row();
                });
        });
    }

    // ----------------------------------------------------------- quest log
    fn quest_log(&mut self, root: &mut Ui) {
        let height = if self.log_expanded { 174.0 } else { 42.0 };
        egui::Panel::bottom("wb_quest_log")
            .resizable(false)
            .exact_size(height)
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(Margin::symmetric(16, 7)),
            )
            .show(root, |ui| {
                ui.horizontal(|ui| {
                    let _ = icon_tile(ui, Icon::Clock, GREEN, 24.0);
                    ui.label(
                        RichText::new("Quest Log")
                            .font(font_xbold(12.5))
                            .color(TEXT),
                    );
                    ui.label(
                        RichText::new(format!("{} entries", self.logs.len()))
                            .font(font_regular(11.0))
                            .color(MUTED),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let label = if self.log_expanded { "Hide" } else { "Show" };
                        let toggle = btn_width(
                            ui,
                            Some(if self.log_expanded {
                                Icon::ChevronDown
                            } else {
                                Icon::ArrowRight
                            }),
                            label,
                            ButtonKind::Flat,
                            ButtonSize::Tiny,
                            true,
                            78.0,
                        );
                        if toggle.clicked() {
                            self.log_expanded = !self.log_expanded;
                        }
                        if self.log_expanded
                            && btn_width(
                                ui,
                                Some(Icon::Trash),
                                "Clear",
                                ButtonKind::Flat,
                                ButtonSize::Tiny,
                                true,
                                76.0,
                            )
                            .clicked()
                        {
                            self.logs.clear();
                        }
                    });
                });
                if self.log_expanded {
                    ui.add_space(2.0);
                    inset_frame().show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("quest_log_scroll")
                            .stick_to_bottom(true)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if self.logs.is_empty() {
                                    ui.label(
                                        RichText::new(
                                            "Ready. Pick a tool in the Quest Path to begin.",
                                        )
                                        .font(font_regular(11.5))
                                        .color(MUTED),
                                    );
                                }
                                for line in &self.logs {
                                    let lower = line.to_ascii_lowercase();
                                    let color = if lower.contains("failed")
                                        || lower.contains("error")
                                        || lower.contains("warning")
                                    {
                                        Color32::from_rgb(255, 156, 138)
                                    } else if lower.contains("completed")
                                        || lower.contains("switched")
                                        || lower.contains("finished")
                                        || lower.contains("ok:")
                                        || lower.contains("ready")
                                    {
                                        GREEN_LIGHT
                                    } else if lower.contains("dry run")
                                        || lower.contains("skipping")
                                    {
                                        GOLD
                                    } else {
                                        TEXT_SOFT
                                    };
                                    ui.label(
                                        RichText::new(line)
                                            .font(font_mono(11.0))
                                            .color(color),
                                    );
                                }
                            });
                    });
                }
                let clip = ui.clip_rect();
                ui.painter().hline(
                    clip.x_range(),
                    clip.top() + 1.0,
                    Stroke::new(2.0, BORDER),
                );
            });
    }

    // ------------------------------------------------------------- content
    fn content(&mut self, root: &mut Ui) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BG)
                    .inner_margin(Margin::symmetric(24, 16)),
            )
            .show(root, |ui| {
                let mut area = egui::ScrollArea::vertical()
                    .id_salt("main_scroll")
                    .auto_shrink([false, false]);
                if self.scroll_top_pending {
                    area = area.vertical_scroll_offset(0.0);
                }
                area.show(ui, |ui| {
                    match self.tab {
                        Tab::Dashboard => self.dashboard_tab(ui),
                        Tab::Merge => self.merge_tab(ui),
                        Tab::Session => self.session_tab(ui),
                        Tab::Tasks => self.tasks_tab(ui),
                        Tab::Backups => self.backups_tab(ui),
                        Tab::Router => self.router_tab(ui),
                    }
                    ui.add_space(24.0);
                });
                self.scroll_top_pending = false;
            });
    }

    // -------------------------------------------------------------- toasts
    fn render_toasts(&mut self, ctx: &egui::Context) {
        if self.toasts.is_empty() {
            return;
        }
        self.toasts
            .retain(|toast| toast.created.elapsed().as_secs_f32() <= 3.7);
        if self.toasts.is_empty() {
            return;
        }
        let mut expired: Vec<u64> = Vec::new();
        let log_height = if self.log_expanded { 174.0 } else { 42.0 };
        let start = self.toasts.len().saturating_sub(4);
        egui::Area::new(egui::Id::unique("wb_toasts"))
            .order(egui::Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, [-20.0, -(log_height + 14.0)])
            .interactable(false)
            .show(ctx, |ui| {
                ui.vertical(|ui| {
                    for toast in &self.toasts[start..] {
                        if draw_toast(ui, toast) {
                            expired.push(toast.id);
                        }
                    }
                });
            });
        self.toasts.retain(|toast| !expired.contains(&toast.id));
        ctx.request_repaint_after(Duration::from_millis(33));
    }
}

impl eframe::App for QuestApp {
    fn ui(&mut self, root: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        while let Ok(msg) = self.rx.try_recv() {
            self.handle_msg(msg);
        }

        // Periodic process detection (every 4 seconds).
        if self.last_process_check.elapsed() >= Duration::from_secs(4) {
            self.last_process_check = Instant::now();
            self.poll_processes();
        }
        // Periodic router status refresh (every 10 seconds).
        if self.last_router_refresh.elapsed() >= Duration::from_secs(10) && !self.is_busy("router") {
            self.refresh_router_status();
        }
        // Periodic automatic update check (every 6 hours while running).
        if self.update_settings.auto_check
            && !self.update_busy
            && self.last_update_check.elapsed() >= Duration::from_secs(6 * 60 * 60)
        {
            self.start_update_check(false);
        }

        // Close guard while destructive operations are running.
        if ctx.input(|i| i.viewport().close_requested()) && self.critical_busy() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.push_toast(
                ToastKind::Error,
                "Operation in progress",
                "Close is blocked until the running migration, rollback or switch finishes.",
                0,
            );
        }

        let (f5, ctrl_q, esc) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::F5),
                i.modifiers.ctrl && i.key_pressed(egui::Key::Q),
                i.key_pressed(egui::Key::Escape),
            )
        });
        if f5 {
            self.refresh_all();
        }
        if ctrl_q {
            if self.critical_busy() {
                self.push_toast(
                    ToastKind::Error,
                    "Cannot exit yet",
                    "A migration, rollback or login switch is still running.",
                    0,
                );
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        if esc {
            if !self.close_top_modal() {
                self.confirm_merge = false;
                self.confirm_repair = false;
                self.confirm_restore = false;
                self.confirm_rollback = false;
                self.sess_confirm = false;
                self.confirm_kill = false;
                self.confirm_restart = false;
            }
        }

        ctx.request_repaint_after(Duration::from_millis(180));

        self.top_hud(root);
        self.quest_log(root);
        self.sidebar(root);
        self.content(root);
        self.render_toasts(&ctx);
        modals::draw_modals(self, &ctx);
    }
}
