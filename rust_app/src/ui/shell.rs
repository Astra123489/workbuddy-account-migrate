//! Application shell: top HUD, quest sidebar, content area, quest log dock,
//! toasts, keyboard shortcuts and the close guard.

use super::*;
use eframe::egui::{
    Align, Align2, CornerRadius, Layout, Margin, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2,
};

fn section_label(ui: &mut Ui, text: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(text).font(font_bold(10.5)).color(MUTED));
    ui.add_space(2.0);
}

/// One item in the Nori-style sidebar navigation list.
fn quest_nav_node(ui: &mut Ui, tab: Tab, selected: bool, _is_last: bool) -> bool {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 34.0), Sense::click());
    let hover = resp.hovered();
    let clicked = resp.clicked();
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let radius = CornerRadius::same(9);
        if selected {
            painter.rect_filled(rect, radius, GREEN_TINT);
        } else if hover {
            painter.rect_filled(rect, radius, CARD_HI);
        }
        if resp.has_focus() {
            painter.rect_stroke(
                rect.expand(1.5),
                CornerRadius::same(10),
                Stroke::new(2.0, NORI_ACCENT_SOFT),
                StrokeKind::Outside,
            );
        }
        let icon_color = if selected {
            GREEN_LIGHT
        } else if hover {
            TEXT
        } else {
            MUTED
        };
        let icon_rect = Rect::from_center_size(
            Pos2::new(rect.left() + 17.0, rect.center().y),
            Vec2::splat(16.0),
        );
        draw_icon(painter, icon_rect, tab.icon(), icon_color);
        let text_color = if selected {
            GREEN_LIGHT
        } else if hover {
            TEXT
        } else {
            TEXT_SOFT
        };
        let font = if selected {
            font_bold(12.5)
        } else {
            font_regular(12.5)
        };
        painter.text(
            Pos2::new(rect.left() + 32.0, rect.center().y),
            Align2::LEFT_CENTER,
            tab.long_label(),
            font,
            text_color,
        );
    }
    resp.on_hover_text(format!("Open {}", tab.long_label()));
    clicked
}

fn fmt_credit_balance(value: f64) -> String {
    if (value - value.round()).abs() < 0.005 {
        format!("{}", value.round() as i64)
    } else {
        format!("{value:.2}")
    }
}

/// Header model block: selected model name, free quota / paid credits pill
/// and the switch button next to it. Returns `Some(to_paid)` when pressed.
fn header_model_block(ui: &mut Ui, h: &crate::header_model::HeaderModel) -> Option<bool> {
    ui.spacing_mut().item_spacing.x = 8.0;
    let mut hover = format!("Selected model: {} ({})", h.model_name, h.model_id);
    if !h.session_title.is_empty() {
        hover.push_str(&format!("\nConversation: {}", truncate(&h.session_title, 60)));
    } else if !h.session_id.is_empty() {
        hover.push_str(&format!("\nConversation: {}", short_id(&h.session_id)));
    }
    hover.push_str(match h.source {
        crate::header_model::ModelSource::Live => "\nSource: live WorkBuddy composer",
        crate::header_model::ModelSource::Database => "\nSource: latest conversation in WorkBuddy",
        crate::header_model::ModelSource::RouterConfig => "\nSource: Auto Router model",
    });
    let _ = ui
        .add(
            egui::Label::new(
                RichText::new(truncate(&h.model_name, 22))
                    .font(font_bold(12.5))
                    .color(NORI_TEXT_STRONG),
            )
            .sense(Sense::hover()),
        )
        .on_hover_text(hover);
    if h.paid_line.is_none() {
        let _ = pill_icon(ui, Icon::Info, "No credit line", MUTED).on_hover_text(
            "This model has no free-quota / paid-credits pair to switch between.",
        );
        return None;
    }
    if h.on_paid {
        let tip = if h.credits.known {
            format!(
                "This conversation runs on paid credits ({} left on this account).",
                fmt_credit_balance(h.credits.balance)
            )
        } else {
            "This conversation runs on paid credits.".to_string()
        };
        let _ = pill_icon(ui, Icon::Coin, "Paid credits", GOLD).on_hover_text(tip);
    } else if !h.free.known {
        let _ = pill_icon(ui, Icon::Info, "Free quota", MUTED)
            .on_hover_text("Free quota state is not known yet for this model.");
    } else if h.free.exhausted {
        let tip = match &h.free.reset_text {
            Some(reset) => {
                format!("Free quota is exhausted on this account \u{b7} resets {reset}.")
            }
            None => "Free quota is exhausted on this account.".to_string(),
        };
        let _ = pill_icon(ui, Icon::Warning, "Free quota", DANGER).on_hover_text(tip);
    } else {
        let _ = pill_icon(ui, Icon::Leaf, "Free quota", GREEN)
            .on_hover_text("This conversation runs on the free daily quota.");
    }
    let label = if h.on_paid { "Use free quota" } else { "Use credits" };
    let kind = if h.on_paid {
        ButtonKind::Primary
    } else {
        ButtonKind::Gold
    };
    let enabled = h.can_switch();
    let resp = btn_tiny_icon(ui, Icon::ArrowRight, label, kind, enabled);
    let resp = match &h.blocked {
        Some(reason) => resp.on_hover_text(reason),
        None if h.on_paid => resp.on_hover_text(
            "Switch this conversation back to free quota. WorkBuddy restarts and reopens it on the free model.",
        ),
        None => resp.on_hover_text(
            "Switch this conversation to paid credits. WorkBuddy restarts and reopens it on the paid model.",
        ),
    };
    if enabled && resp.clicked() {
        return Some(!h.on_paid);
    }
    None
}

/// Header account block: signed-in account, paid-credit balance and the
/// free-quota availability of the selected model.
struct AccountHeader {
    email: String,
    balance_text: String,
    balance_known: bool,
    balance_unavailable: bool,
    /// Selected model's free quota on this account: `Some(true)` available,
    /// `Some(false)` exhausted, `None` while unknown.
    available: Option<bool>,
    /// Hover text for the availability pill.
    state_tip: String,
}

impl QuestApp {
    /// Signed-in account uid: read fresh from the client's account snapshot,
    /// with the diagnostics snapshot and the router decision as fallbacks.
    pub(super) fn current_account_uid(&self) -> String {
        let custom = self.custom_dir_opt();
        let (uid, _) = accounts::current_account(self.edition, custom.as_deref());
        if !uid.is_empty() {
            return uid;
        }
        if let Some(diag) = &self.diag {
            if let Some(acc) = diag.accounts.iter().find(|a| a.is_current) {
                if !acc.user_id.is_empty() {
                    return acc.user_id.clone();
                }
            }
            if !diag.client_login_uid.is_empty() {
                return diag.client_login_uid.clone();
            }
        }
        if let Some(decision) = &self.router_decision {
            return json_text(decision, "current_uid");
        }
        String::new()
    }

    /// Current account email, paid-credit balance and the free-quota state of
    /// the model selected in WorkBuddy (the same state the Auto Router
    /// accounts & credits table shows for this account).
    fn current_account_summary(&self) -> AccountHeader {
        let uid = self.current_account_uid();
        let mut email = String::new();
        if let Some(diag) = &self.diag {
            if let Some(acc) = diag
                .accounts
                .iter()
                .find(|a| !uid.is_empty() && a.user_id == uid)
                .or_else(|| diag.accounts.iter().find(|a| a.is_current))
            {
                email = acc.email.clone();
            }
            if email.is_empty() && !diag.client_nickname.is_empty() {
                email = diag.client_nickname.clone();
            }
        }
        if email.is_empty() {
            if let Some(decision) = &self.router_decision {
                email = json_text(decision, "current_email");
            }
        }
        if email.is_empty() {
            email = uid.clone();
        }
        let header = self
            .header_model
            .as_ref()
            .filter(|_h| !uid.is_empty() && self.header_uid == uid);
        let available = header.and_then(|h| h.free_available());
        let state_tip = match header {
            Some(h) => h.account_quota_tip(),
            None => "Free quota state of the selected model is not known yet.".to_string(),
        };
        let credit = self.credits.iter().find(|c| c.uid == uid);
        let balance_text = match credit {
            Some(c) if c.balance_ok && !c.balance.trim().is_empty() => {
                format!("{} credits left", c.balance.trim())
            }
            Some(c) if !c.balance_ok && !c.balance_error.trim().is_empty() => {
                "Credits unavailable".to_string()
            }
            _ => "Credits loading…".to_string(),
        };
        let balance_known = credit
            .map(|c| c.balance_ok && !c.balance.trim().is_empty())
            .unwrap_or(false);
        let balance_unavailable = credit
            .map(|c| !c.balance_ok && !c.balance_error.trim().is_empty())
            .unwrap_or(false);
        AccountHeader {
            email,
            balance_text,
            balance_known,
            balance_unavailable,
            available,
            state_tip,
        }
    }

    // ------------------------------------------------------------- top HUD
    fn top_hud(&mut self, root: &mut Ui) {
        let account = self.current_account_summary();
        let header = self.header_model.clone();
        let mut switch_click: Option<bool> = None;
        egui::Panel::top("wb_top_hud")
            .resizable(false)
            .exact_size(60.0)
            .frame(
                egui::Frame::new()
                    .fill(NORI_SURFACE)
                    .inner_margin(Margin::symmetric(16, 8)),
            )
            .show(root, |ui| {
                ui.horizontal(|ui| {
                    let _ = brand_logo(ui, 30.0);
                    ui.add_space(2.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(
                            RichText::new("WorkBuddy Quest")
                                .font(font_bold(17.0))
                                .color(NORI_TEXT_STRONG),
                        );
                        ui.label(
                            RichText::new("Account migration & routing toolkit")
                                .font(font_regular(10.5))
                                .color(MUTED),
                        );
                    });
                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(4.0);
                    if account.email.is_empty() {
                        ui.label(
                            RichText::new("No active account detected")
                                .font(font_regular(12.0))
                                .color(MUTED),
                        );
                    } else {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(truncate(&account.email, 34))
                                        .font(font_bold(12.5))
                                        .color(NORI_TEXT_STRONG),
                                )
                                .on_hover_text(&account.email);
                                let (state_label, state_color, state_icon) =
                                    match account.available {
                                        Some(true) => ("Available", GREEN, Icon::Check),
                                        Some(false) => ("Exhausted", DANGER, Icon::Warning),
                                        None => ("Unknown", MUTED, Icon::Info),
                                    };
                                let _ = pill_icon(ui, state_icon, state_label, state_color)
                                    .on_hover_text(&account.state_tip);
                            });
                            ui.label(
                                RichText::new(&account.balance_text)
                                    .font(font_regular(11.0))
                                    .color(if account.balance_known {
                                        GOLD
                                    } else if account.balance_unavailable {
                                        NORI_DANGER_TEXT
                                    } else {
                                        MUTED
                                    }),
                            );
                        });
                    }
                    if let Some(h) = &header {
                        ui.add_space(8.0);
                        ui.separator();
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            if let Some(to_paid) = header_model_block(ui, h) {
                                switch_click = Some(to_paid);
                            }
                        });
                    }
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
                    clip.bottom() - 0.5,
                    Stroke::new(1.0, NORI_BORDER_SUBTLE),
                );
            });
        if let Some(to_paid) = switch_click {
            self.switch_header_model(to_paid);
        }
    }

    // -------------------------------------------------------------- sidebar
    fn sidebar(&mut self, root: &mut Ui) {
        egui::Panel::left("wb_sidebar")
            .resizable(false)
            .exact_size(228.0)
            .frame(
                egui::Frame::new()
                    .fill(SIDEBAR)
                    .inner_margin(Margin::symmetric(12, 8)),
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
                    clip.right() - 0.5,
                    clip.y_range(),
                    Stroke::new(1.0, NORI_BORDER_SUBTLE),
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
                &[("Intl", intl), ("Domestic", !intl)],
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
        section_label(ui, "Tools");
        let tabs: Vec<Tab> = Tab::ALL
            .into_iter()
            .filter(|tab| tab.is_visible(&self.ui_settings))
            .collect();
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
        section_label(ui, "Quick Actions");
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
                let pages = btn_width(
                    ui,
                    Some(Icon::Sliders),
                    "Pages",
                    ButtonKind::Secondary,
                    ButtonSize::Tiny,
                    true,
                    btn_w,
                )
                .on_hover_text("Choose which pages are visible in the sidebar");
                if pages.clicked() {
                    self.open_settings();
                }
                ui.end_row();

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
                ui.end_row();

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
                    .inner_margin(Margin::symmetric(16, 6)),
            )
            .show(root, |ui| {
                ui.horizontal(|ui| {
                    let _ = icon_tile(ui, Icon::Clock, GREEN, 22.0);
                    ui.label(
                        RichText::new("Activity Log")
                            .font(font_bold(12.0))
                            .color(NORI_TEXT_STRONG),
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
                                            "Ready. Pick a tool from the sidebar to begin.",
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
                                        NORI_DANGER_TEXT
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
                                        NORI_TEXT_LABEL
                                    };
                                    ui.label(
                                        RichText::new(line)
                                            .font(font_mono(11.5))
                                            .color(color),
                                    );
                                }
                            });
                    });
                }
                let clip = ui.clip_rect();
                ui.painter().hline(
                    clip.x_range(),
                    clip.top() + 0.5,
                    Stroke::new(1.0, NORI_BORDER_SUBTLE),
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
                        Tab::Queue => self.queue_tab(ui),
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
        while let Ok(event) = self.queue_rx.try_recv() {
            self.handle_queue_event(event);
        }

        // A detached copy of Quest was started to restart the client with the
        // automation debug port (the previous instance shared WorkBuddy's job).
        if self.pending_restart {
            self.pending_restart = false;
            self.restart_client_with_automation();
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
        // Periodic header model probe (every 3 seconds): live composer model
        // or the latest conversation, so the header follows the client.
        if self.last_header_probe.elapsed() >= Duration::from_secs(3) {
            self.refresh_header_probe();
        }
        // Keep the current account's paid-credit balance fresh for the header
        // (every 60 seconds, or at once when the signed-in account changed).
        if !self.header_uid.is_empty()
            && (self.last_credit_uid != self.header_uid
                || self.last_credit_refresh.elapsed() >= Duration::from_secs(60))
        {
            self.refresh_current_credit();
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
                "Close is blocked until the running migration, rollback or switch finishes.");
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
                    "A migration, rollback or login switch is still running.");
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
