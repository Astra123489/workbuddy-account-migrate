//! Handling of background messages: state updates, toasts and logs.

use super::*;

impl QuestApp {
    pub(super) fn handle_queue_event(&mut self, event: prompt_queue::QueueEvent) {
        match event {
            prompt_queue::QueueEvent::Log(line) => self.push_log(line),
            prompt_queue::QueueEvent::Notice {
                title,
                detail,
                error,
            } => {
                self.push_toast(
                    if error {
                        ToastKind::Error
                    } else {
                        ToastKind::Success
                    },
                    title,
                    detail,
                );
            }
            prompt_queue::QueueEvent::RouterCheck => {
                self.push_log("Prompt queue asked the auto router to check quotas.");
                self.check_now();
            }
        }
    }

    pub(super) fn handle_msg(&mut self, msg: Msg) {
        match msg {
            Msg::Log(line) => self.push_log(line),
            Msg::Diagnostics(diag) => {
                self.set_busy("diag", false);
                let source_ok = diag
                    .accounts
                    .iter()
                    .any(|a| a.user_id == self.merge_source && a.user_id != self.merge_target);
                if self.merge_source.is_empty() || !source_ok {
                    self.merge_source = diag
                        .accounts
                        .iter()
                        .filter(|a| !a.is_current)
                        .map(|a| a.user_id.clone())
                        .next()
                        .unwrap_or_default();
                }
                if self.merge_target.is_empty()
                    || !diag.accounts.iter().any(|a| a.user_id == self.merge_target)
                {
                    self.merge_target = diag
                        .accounts
                        .iter()
                        .find(|a| a.is_current)
                        .map(|a| a.user_id.clone())
                        .unwrap_or_default();
                }
                if let Some(sel) = &self.selected_account {
                    if !diag.accounts.iter().any(|a| &a.user_id == sel) {
                        self.selected_account = None;
                    }
                }
                if self.quick_switch_open {
                    self.quick_switch_accounts = diag.saved_accounts.clone();
                    if let Some(sel) = &self.quick_switch_selected {
                        if !self.quick_switch_accounts.iter().any(|a| &a.uid == sel) {
                            self.quick_switch_selected = None;
                        }
                    }
                }
                self.diag = Some(*diag);
            }
            Msg::Sessions(rows) => {
                self.set_busy("sessions", false);
                self.sessions = rows;
                self.sessions_loaded = true;
                self.ensure_session_selection();
            }
            Msg::SessionTargets(targets) => {
                if !self.sess_target_uid.is_empty()
                    && !targets.iter().any(|a| a.uid == self.sess_target_uid)
                {
                    self.sess_target_uid.clear();
                }
                self.sess_targets = targets;
            }
            Msg::SessionPreview {
                info,
                target_row,
                title_clash,
            } => {
                if self.sess_selected.as_deref() == Some(info.session_id.as_str()) {
                    self.sess_preview = Some((*info, target_row, title_clash));
                }
            }
            Msg::Backups(rows) => {
                self.set_busy("backups", false);
                if let Some(sel) = &self.backup_selected {
                    if !rows.iter().any(|b| &b.tag == sel) {
                        self.backup_selected = None;
                        self.confirm_rollback = false;
                    }
                }
                self.backups = rows;
                self.backups_loaded = true;
            }
            Msg::Tasks { rows, sessions } => {
                self.set_busy("tasks", false);
                self.tasks = rows;
                self.task_sessions = sessions;
                self.tasks_loaded = true;
                if !self.task_target.is_empty()
                    && !self
                        .task_sessions
                        .iter()
                        .any(|s| json_text(s, "id") == self.task_target)
                {
                    self.task_target.clear();
                }
            }
            Msg::Usage(report) => {
                self.set_busy("usage", false);
                let summary = format!(
                    "Usage scan complete: {} day(s) with activity, {} transcript file(s).",
                    report.days.len(),
                    report.files_scanned
                );
                self.push_log(summary);
                if report.from_cache {
                } else {
                    self.push_toast(ToastKind::Success, "Usage scan complete", "");
                }
                self.usage = Some(*report);
                // Publish the fresh local summary and pull the other devices'
                // summaries when usage sharing is on and the gist is in use.
                let auto_sync = self.quota_sync.usage_sync
                    && (self.quota_sync.enabled || !self.quota_sync.gist_id.trim().is_empty())
                    && self.last_usage_sync.elapsed() >= Duration::from_secs(30);
                if auto_sync {
                    self.refresh_usage_sync(false);
                }
            }
            Msg::Credits(results) => {
                let was_checkin = self.is_busy("checkin");
                self.set_busy("credits", false);
                self.set_busy("checkin", false);
                let ok_count = results.iter().filter(|r| r.balance_ok).count();
                let mut message = format!(
                    "Credits refreshed: {ok_count}/{} balance(s) loaded.",
                    results.len()
                );
                if was_checkin {
                    let done = results
                        .iter()
                        .filter(|r| r.checked_in_today == Some(true))
                        .count();
                    message.push_str(&format!(" {done} account(s) checked in today."));
                }
                self.push_log(message);
                if was_checkin {
                    for c in &results {
                        let (label, _) = checkin_state_info(c);
                        let credit = if c.checkin_credit.trim().is_empty() {
                            String::new()
                        } else {
                            format!(" (+{})", c.checkin_credit.trim())
                        };
                        let message = if c.checkin_message.trim().is_empty() {
                            String::new()
                        } else {
                            format!(" - {}", c.checkin_message.trim())
                        };
                        self.push_log(format!("{}{} : {}{}", c.email, credit, label, message));
                    }
                    let summary = results.clone();
                    self.credits = results;
                    self.credits_loaded = true;
                    self.push_toast(ToastKind::Success, "Daily check-in complete", "");
                    self.checkin_summary = Some(summary);
                    self.close_all_other_modals(ModalKind::Checkin);
                    self.checkin_open = true;
                } else {
                    let non_empty = !results.is_empty();
                    self.credits = results;
                    self.credits_loaded = true;
                    if non_empty {
                        self.push_toast(ToastKind::Success, "Credits refreshed", "");
                    } else {
                    }
                }
                self.recompute_header_model();
            }
            Msg::RouterAccounts(accounts) => {
                self.router_accounts = accounts;
                self.recompute_header_model();
            }
            Msg::HeaderProbe(probe) => {
                self.set_busy("header_probe", false);
                self.header_probe = *probe;
                self.recompute_header_model();
            }
            Msg::HeaderSwitchDone {
                to_paid,
                ok,
                message,
            } => {
                self.set_busy("header_switch", false);
                if !message.trim().is_empty() {
                    self.push_log(message.clone());
                }
                if ok {
                    self.push_toast(
                        ToastKind::Success,
                        if to_paid {
                            "Using paid credits"
                        } else {
                            "Using free quota"
                        },
                        truncate(&message, 90),
                    );
                } else {
                    self.push_toast(
                        ToastKind::Error,
                        "Model switch failed",
                        truncate(&message, 90),
                    );
                }
                // The DB / cap state just changed: refresh the header and the
                // router snapshot right away instead of waiting for the timer.
                self.recompute_header_model();
                self.last_header_probe = Instant::now() - Duration::from_secs(10);
                self.refresh_header_probe();
                self.refresh_router_status();
            }
            Msg::CreditOne(credit) => {
                self.set_busy("credit_one", false);
                if let Some(credit) = credit {
                    let credit = *credit;
                    if !credit.uid.is_empty() {
                        let keep_known = self
                            .credits
                            .iter()
                            .find(|c| c.uid == credit.uid)
                            .map(|c| c.balance_ok)
                            .unwrap_or(false);
                        // A transient fetch failure must not wipe a balance
                        // that was already known.
                        if credit.balance_ok || !keep_known {
                            if let Some(slot) =
                                self.credits.iter_mut().find(|c| c.uid == credit.uid)
                            {
                                *slot = credit;
                            } else {
                                self.credits.push(credit);
                            }
                        }
                    }
                }
                self.recompute_header_model();
            }
            Msg::RouterDecision(decision) => {
                self.set_busy("router", false);
                self.set_busy("checknow", false);
                self.router_status_loaded = true;
                self.router_switches_today = RouterState::load().switch_count_today();
                let action = decision
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let previous_error = self.router_error.clone();
                let explicit_error = decision
                    .get("error")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string);
                let new_error = explicit_error.or_else(|| {
                    if action == "error" {
                        Some(
                            decision
                                .get("reason")
                                .and_then(Value::as_str)
                                .unwrap_or("Router evaluation failed.")
                                .to_string(),
                        )
                    } else {
                        None
                    }
                });
                if let Some(err) = new_error {
                    if previous_error.as_deref() != Some(err.as_str()) {
                        self.push_toast(
                            ToastKind::Error,
                            "Router check failed",
                            truncate(&err, 90));
                    }
                    self.router_error = Some(err);
                } else {
                    self.router_error = None;
                }
                // Only a real router cycle (`run_once`) records `switch_ok`. A
                // read-only status refresh (`evaluate`) also reports action
                // "switch" when a switch is merely ready — that must not be
                // toasted as a failed switch.
                if let Some(switch_ok) = switch_outcome(&decision) {
                    let switch_msg = decision
                        .get("switch_message")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if switch_ok {
                        if !switch_msg.is_empty() {
                            self.push_log(switch_msg);
                        }
                        if action == "use_credit" {
                            self.push_toast(ToastKind::Success, "Switched conversation to credits", "");
                        } else if action == "use_free" {
                            self.push_toast(ToastKind::Success, "Moved conversation back to free quota", "");
                        } else {
                            self.push_toast(ToastKind::Success, "Account switched", "");
                        }
                        self.refresh_diagnostics();
                    } else {
                        if !switch_msg.is_empty() {
                            self.push_log(format!("Account switch failed: {switch_msg}"));
                        }
                        self.push_toast(
                            ToastKind::Error,
                            if action == "use_credit" {
                                "Credit fallback failed"
                            } else if action == "use_free" {
                                "Free quota fallback failed"
                            } else {
                                "Account switch failed"
                            },
                            truncate(&switch_msg, 90));
                    }
                }
                self.router_decision = Some(decision);
            }
            Msg::RouterLogs(lines) => {
                for line in lines {
                    self.push_log(line);
                }
            }
            Msg::RouterError(err) => {
                self.set_busy("router", false);
                self.set_busy("checknow", false);
                if self.router_error.as_deref() != Some(err.as_str()) {
                    self.push_toast(
                        ToastKind::Error,
                        "Router error",
                        truncate(&err, 90));
                }
                self.router_error = Some(err);
            }
            Msg::QuotaSync(result) => {
                self.set_busy("quota_sync", false);
                match result {
                    Ok(outcome) => {
                        if !outcome.gist_id.is_empty() {
                            self.quota_sync.gist_id = outcome.gist_id.clone();
                        }
                        if outcome.synced_at_ms > 0.0 {
                            self.quota_sync.last_sync_ms = outcome.synced_at_ms;
                            self.quota_sync.last_error.clear();
                            self.save_quota_sync_settings();
                        }
                        if !outcome.message.is_empty() {
                            self.push_log(&outcome.message);
                        }
                        // Re-evaluate with the merged caps so the table and the
                        // router pick up accounts exhausted on another machine.
                        self.refresh_router_status();
                    }
                    Err(err) => {
                        self.quota_sync.last_error = err.clone();
                        self.save_quota_sync_settings();
                        if self.router_error.as_deref() != Some(err.as_str()) {
                            self.push_log(format!("Quota sync failed: {err}"));
                        }
                    }
                }
            }
            Msg::UsageSync(result) => {
                self.set_busy("usage_sync", false);
                match result {
                    Ok(outcome) => {
                        self.usage_sync_error.clear();
                        if !outcome.gist_id.is_empty() {
                            self.quota_sync.gist_id = outcome.gist_id.clone();
                        }
                        if outcome.synced_at_ms > 0.0 {
                            self.quota_sync.last_usage_sync_ms = outcome.synced_at_ms;
                        }
                        self.usage_sync_doc = outcome.doc;
                        if !outcome.message.is_empty() {
                            self.push_log(&outcome.message);
                        }
                    }
                    Err(err) => {
                        if self.usage_sync_error != err {
                            self.push_log(format!("Usage sync failed: {err}"));
                        }
                        self.usage_sync_error = err;
                    }
                }
            }
            Msg::MonitorState => {
                let stopping = self
                    .monitor_stop
                    .as_ref()
                    .map(|s| s.load(std::sync::atomic::Ordering::Relaxed))
                    .unwrap_or(true);
                if stopping {
                    self.monitor_running = false;
                    self.monitor_stop = None;
                    self.monitor_cmd = None;
                }
            }
            Msg::TaskCommands(cmds) => {
                self.set_busy("commands", false);
                self.push_log(format!("Generated {} TaskCreate command(s).", cmds.len()));
                self.push_toast(ToastKind::Success, "TaskCreate commands generated", "");
                self.task_commands = cmds;
            }
            Msg::TaskDone { key, ok, summary } => {
                self.set_busy(&key, false);
                if !summary.is_empty() {
                    self.push_log(summary.clone());
                }
                let failed = |app: &mut QuestApp, detail: &str| {
                    app.push_toast(ToastKind::Error, "Operation failed", truncate(detail, 92));
                };
                match key.as_str() {
                    "merge" => {
                        if ok {
                            self.push_toast(ToastKind::Success, "Account merge complete", "");
                            self.sessions_loaded = false;
                            self.backups_loaded = false;
                            self.tasks_loaded = false;
                        } else {
                            failed(self, &summary);
                        }
                        self.refresh_diagnostics();
                        if ok {
                            self.open_restart_prompt(
                                "Account merge finished. Restart WorkBuddy to load the migrated account data?",
                            );
                        }
                    }
                    "repair" => {
                        if ok {
                            self.push_toast(ToastKind::Success, "Groups repaired", "");
                        } else {
                            failed(self, &summary);
                        }
                        self.refresh_diagnostics();
                        if ok {
                            self.open_restart_prompt(
                                "Group repair finished. Restart WorkBuddy so the repaired conversations appear?",
                            );
                        }
                    }
                    "switch" => {
                        if ok {
                            self.push_toast(ToastKind::Success, "Login switched", "");
                            self.sessions_loaded = false;
                            self.backups_loaded = false;
                            self.tasks_loaded = false;
                            self.credits_loaded = false;
                            self.refresh_credits(false);
                        } else {
                            failed(self, &summary);
                        }
                        self.refresh_diagnostics();
                    }
                    "label" => {
                        if ok {
                        } else {
                            failed(self, &summary);
                        }
                        self.refresh_diagnostics();
                    }
                    "session" | "session_dry" => {
                        let dry = key == "session_dry";
                        if ok {
                            if dry {
                                self.push_toast(ToastKind::Success, "Pre-check complete", "");
                            } else {
                                self.push_toast(ToastKind::Success, "Session migrated", "");
                                self.backups_loaded = false;
                                self.tasks_loaded = false;
                            }
                        } else {
                            failed(self, &summary);
                        }
                        self.refresh_sessions();
                        self.refresh_preview();
                        if ok && !dry {
                            self.open_restart_prompt(
                                "Session migration finished. Restart WorkBuddy to open the updated conversation?",
                            );
                        }
                    }
                    "restore" => {
                        if ok {
                            self.push_toast(ToastKind::Success, "Tasks restored", "");
                            self.tasks_loaded = false;
                        } else {
                            failed(self, &summary);
                        }
                        self.refresh_tasks();
                    }
                    "commands" => {
                        if ok {
                            self.push_toast(ToastKind::Success, "Task commands generated", "");
                        } else {
                            failed(self, &summary);
                        }
                    }
                    "client_automation" => {
                        if ok {
                            self.push_toast(
                                ToastKind::Success,
                                "Client restarted with automation",
                                "WorkBuddy is reopening with the debug port.",
                            );
                            self.poll_processes();
                            self.last_process_check = Instant::now();
                        } else {
                            failed(self, &summary);
                        }
                    }
                    "rollback" => {
                        if ok {
                            self.push_toast(ToastKind::Success, "Rollback complete", "");
                            self.sessions_loaded = false;
                            self.tasks_loaded = false;
                            self.backups_loaded = false;
                        } else {
                            failed(self, &summary);
                        }
                        self.refresh_backups();
                        self.refresh_diagnostics();
                        if ok {
                            self.open_restart_prompt(
                                "Rollback finished. Restart WorkBuddy to load the restored data?",
                            );
                        }
                    }
                    _ => {
                        if ok {
                        } else {
                            failed(self, &summary);
                        }
                    }
                }
            }
            Msg::ProcessDone {
                action,
                ok,
                summary,
            } => {
                self.set_busy("process_launch", false);
                self.set_busy("process_restart", false);
                self.set_busy("process_kill", false);
                self.confirm_kill = false;
                self.confirm_restart = false;
                self.push_log(if summary.trim().is_empty() {
                    format!("WorkBuddy {action} finished.")
                } else {
                    summary.clone()
                });
                let (title, detail) = match action.as_str() {
                    "launch" => ("WorkBuddy launched", "Client launch command completed."),
                    "restart" => ("WorkBuddy restarted", "Client restart command completed."),
                    _ => ("WorkBuddy closed", "Running client processes were closed."),
                };
                if ok {
                    self.push_toast(ToastKind::Success, title, detail);
                } else {
                    self.push_toast(
                        ToastKind::Error,
                        format!("Could not {} WorkBuddy", action),
                        truncate(&summary, 90));
                }
                // Give a freshly started process a moment before the next poll.
                self.poll_processes();
                self.last_process_check = Instant::now();
            }
            Msg::Update(event) => match event {
                UpdateEvent::Checking { manual } => {
                    self.update_busy = true;
                    self.update_status = "Checking for updates...".to_string();
                    if manual {
                        self.push_log("Checking GitHub Releases for updates...");
                    }
                }
                UpdateEvent::UpToDate { latest, manual } => {
                    self.update_busy = false;
                    self.update_info = None;
                    self.update_status = format!("Up to date (v{latest})");
                    self.last_update_check = Instant::now();
                    if manual {
                        self.push_log(format!("WorkBuddy Quest is up to date (v{latest})."));
                        self.push_toast(
                            ToastKind::Info,
                            "Up to date",
                            &format!("You are already running v{latest}."));
                    }
                }
                UpdateEvent::Available { info, manual: _ } => {
                    self.update_busy = false;
                    self.update_status = format!(
                        "Update {} available (current v{})",
                        info.latest_version, info.current_version
                    );
                    let latest = info.latest_version.clone();
                    let has_asset = info.asset_url.is_some();
                    self.update_info = Some(*info);
                    self.last_update_check = Instant::now();
                    self.push_log(format!(
                        "Update available: v{latest} (current v{}).",
                        update::CURRENT_VERSION
                    ));
                    let toast_body = if has_asset && update::auto_install_allowed() {
                        "Open About to install it now, or leave automatic updates enabled."
                    } else if has_asset {
                        "Open About and click Install Update to download it."
                    } else {
                        "This release has no Windows installer asset attached."
                    };
                    self.push_toast(
                        ToastKind::Info,
                        &format!("Update v{latest} available"),
                        toast_body);
                }
                UpdateEvent::Downloading { version } => {
                    self.update_busy = true;
                    self.update_status = format!("Downloading v{version}...");
                    self.push_log(format!("Downloading update v{version}..."));
                }
                UpdateEvent::Verifying { version } => {
                    self.update_status = format!("Verifying v{version} checksum...");
                }
                UpdateEvent::Installing { version } => {
                    self.update_busy = true;
                    self.update_status = format!("Installing v{version} and restarting...");
                    self.push_log(format!(
                        "Installing update v{version}; WorkBuddy Quest will restart."
                    ));
                    self.push_toast(
                        ToastKind::Info,
                        &format!("Installing v{version}"),
                        "The app will reopen automatically after installation.");
                }
                UpdateEvent::Failed { message, manual } => {
                    self.update_busy = false;
                    self.update_status = format!("Update failed: {}", truncate(&message, 120));
                    self.push_log(format!("Update error: {message}"));
                    if manual {
                        self.push_toast(
                            ToastKind::Error,
                            "Update failed",
                            &truncate(&message, 140));
                    }
                }
            },
            Msg::FolderPicked(picked) => {
                self.folder_picking = false;
                if let Some(path) = picked {
                    self.custom_dir = path;
                    self.use_custom = true;
                    self.custom_dirty = false;
                    self.on_edition_path_changed();
                    self.push_log(format!(
                        "Custom WorkBuddy directory set to {}.",
                        self.custom_dir
                    ));
                    self.push_toast(
                        ToastKind::Info,
                        "Custom directory selected",
                        "Accounts and backups now load from that folder.");
                } else {
                    self.push_log("Folder picker closed without choosing a directory.");
                }
            }
            Msg::QueueFilesPicked(paths) => {
                self.queue_files_picking = false;
                if paths.is_empty() {
                    self.push_log("File picker closed without choosing a file.");
                } else {
                    let mut added = Vec::new();
                    for path in paths {
                        match prompt_queue::attachment_from_path(&path) {
                            Ok(seg) => added.push(seg),
                            Err(err) => self.push_toast(
                                ToastKind::Error,
                                "Attachment skipped",
                                err,
                            ),
                        }
                    }
                    if !added.is_empty() {
                        let names: Vec<String> = added
                            .iter()
                            .map(|s| match s {
                                prompt_queue::Segment::Attachment { name, .. } => name.clone(),
                                _ => String::new(),
                            })
                            .collect();
                        let n = added.len();
                        self.insert_queue_segments(added);
                        self.push_log(format!(
                            "Attached {n} file(s) to the prompt: {}",
                            names.join(", ")
                        ));
                    }
                }
            }
            Msg::QueueDraftImported(result) => {
                self.queue_import_busy = false;
                match result {
                    Ok(taken) => {
                        let draft = prompt_queue::RawDraft {
                            composer: taken.composer,
                            blocks: taken.blocks,
                            references: taken.references,
                        };
                        let (files, quotes) = draft.counts();
                        let preview = draft.text_preview();
                        let mut added: Option<String> = None;
                        self.queue.update(|s| {
                            added = s.add_raw_draft(draft);
                        });
                        if let Some(id) = added {
                            let pending = self.queue.snapshot().pending_count();
                            let mut extras: Vec<String> = Vec::new();
                            if files > 0 {
                                extras.push(format!("{files} file(s)"));
                            }
                            if quotes > 0 {
                                extras.push(format!(
                                    "{quotes} quoted repl{}",
                                    if quotes == 1 { "y" } else { "ies" }
                                ));
                            }
                            let suffix = if extras.is_empty() {
                                String::new()
                            } else {
                                format!(" [{}]", extras.join(", "))
                            };
                            let shown = if preview.trim().is_empty() {
                                "(attachments / quotes only)".to_string()
                            } else {
                                truncate(preview.trim(), 60)
                            };
                            self.push_log(format!(
                                "Queued prompt {id}{suffix} copied from WorkBuddy's prompt box: {shown}"
                            ));
                            self.push_toast(
                                ToastKind::Success,
                                "Copied from WorkBuddy",
                                format!(
                                    "{pending} pending in the queue. WorkBuddy's prompt box was cleared."
                                ),
                            );
                        } else {
                            self.push_toast(
                                ToastKind::Error,
                                "Nothing copied",
                                "WorkBuddy's prompt box was empty.".to_string(),
                            );
                        }
                    }
                    Err(err) => {
                        self.push_log(format!("Copy from WorkBuddy failed: {err}"));
                        self.push_toast(ToastKind::Error, "Copy from WorkBuddy failed", err);
                    }
                }
            }
            Msg::QueuePasted { id, result } => {
                self.queue_paste_busy = false;
                match result {
                    Ok(msg) => {
                        self.push_log(format!("Prompt {id}: {msg}"));
                        self.push_toast(
                            ToastKind::Success,
                            "Pasted into WorkBuddy",
                            format!(
                                "Prompt {id} is in WorkBuddy's prompt box (not sent). Edit it there, then send it or copy it back."
                            ),
                        );
                    }
                    Err(err) => {
                        self.push_log(format!("Pasting prompt {id} failed: {err}"));
                        self.push_toast(ToastKind::Error, "Paste to WorkBuddy failed", err);
                    }
                }
            }
            Msg::QueueSelection(result) => {
                self.queue_quote_loading = false;
                match result {
                    Ok(Some(sel)) => {
                        let seg = prompt_queue::Segment::Quote {
                            message_id: sel.message_id.clone(),
                            exact: sel.exact.clone(),
                            start: Some(sel.start),
                            end: Some(sel.end),
                            conversation_id: sel.conversation_id.clone(),
                        };
                        self.insert_queue_segments(vec![seg]);
                        self.queue_quote_open = false;
                        self.queue_quote_no_selection = false;
                        self.push_log(format!(
                            "Quoted the text selected in WorkBuddy: {}",
                            truncate(&sel.preview, 70)
                        ));
                        self.push_toast(
                            ToastKind::Success,
                            "Quoted selection",
                            "The text you selected in WorkBuddy is now a quote chip in the prompt.",
                        );
                    }
                    Ok(None) => {
                        // Nothing selected in a reply: fall back to picking a
                        // whole reply, and say why the list opened.
                        self.queue_quote_no_selection = true;
                        self.queue_quote_open = true;
                        self.refresh_queue_quotes();
                    }
                    Err(err) => {
                        self.queue_quote_no_selection = false;
                        self.queue_quote_open = true;
                        self.queue_quote_msgs.clear();
                        self.queue_quote_error = Some(err);
                    }
                }
            }
            Msg::QueueQuoteCandidates(result) => {
                self.queue_quote_loading = false;
                match result {
                    Ok(found) => {
                        self.queue_quote_conversation = found.conversation_id;
                        self.queue_quote_msgs = found.messages;
                        self.queue_quote_error = None;
                    }
                    Err(err) => {
                        self.queue_quote_msgs.clear();
                        self.queue_quote_error = Some(err);
                    }
                }
            }
        }
    }
}

/// Outcome of a router decision for UI toasts:
/// - `None`: not a switch decision, or a read-only status evaluation that only
///   reports a switch as ready (no `switch_ok` field).
/// - `Some(true)`: a switch / credit fallback was performed.
/// - `Some(false)`: a switch / credit fallback was attempted and failed.
fn switch_outcome(decision: &Value) -> Option<bool> {
    let action = decision
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !matches!(action, "switch" | "use_credit" | "use_free") {
        return None;
    }
    decision.get("switch_ok").and_then(Value::as_bool)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_refresh_switch_ready_is_not_a_failed_switch() {
        let ready = json!({"action": "switch", "reason": "Kimi quota exhausted"});
        assert_eq!(switch_outcome(&ready), None);

        let ok = json!({"action": "switch", "switch_ok": true, "switch_message": "Switched"});
        assert_eq!(switch_outcome(&ok), Some(true));

        let failed = json!({"action": "switch", "switch_ok": false, "switch_message": "boom"});
        assert_eq!(switch_outcome(&failed), Some(false));

        let credit = json!({"action": "use_credit", "switch_ok": true});
        assert_eq!(switch_outcome(&credit), Some(true));

        let stay = json!({"action": "stay"});
        assert_eq!(switch_outcome(&stay), None);
    }
}
