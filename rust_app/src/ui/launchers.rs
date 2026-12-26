//! Background work launchers.  Every slow operation runs on a worker thread
//! and reports back through `Msg`; the UI thread only mutates state and paints.

use super::*;

impl QuestApp {
    // ----------------------------------------------------------- dashboard
    pub(super) fn refresh_diagnostics(&mut self) {
        if self.is_busy("diag") {
            return;
        }
        self.set_busy("diag", true);
        let edition = self.edition;
        let custom = self.custom_dir_opt();
        self.spawn(move |tx| {
            let diag = accounts::get_diagnose_info(edition, custom.as_deref());
            let _ = tx.send(Msg::Diagnostics(Box::new(diag)));
        });
    }

    pub(super) fn refresh_usage(&mut self, cached: bool) {
        if self.is_busy("usage") {
            return;
        }
        self.set_busy("usage", true);
        self.spawn(move |tx| {
            let options = if cached {
                usage::ScanOptions::cached()
            } else {
                usage::ScanOptions {
                    use_cache: false,
                    ..Default::default()
                }
            };
            let report = usage::scan_usage(None, &options);
            let _ = tx.send(Msg::Usage(Box::new(report)));
        });
    }

    /// Publish this machine's usage summary to the shared gist and pull the
    /// other devices' summaries back (network + gh CLI).
    pub(super) fn refresh_usage_sync(&mut self, manual: bool) {
        if self.is_busy("usage_sync") {
            return;
        }
        if !manual && !self.quota_sync.usage_sync {
            return;
        }
        let Some(report) = self.usage.clone() else {
            return;
        };
        self.last_usage_sync = Instant::now();
        self.set_busy("usage_sync", true);
        let mut settings = self.quota_sync.clone();
        self.spawn(move |tx| {
            let result = usage_sync::sync_once(&report, &mut settings);
            // Reload before saving so a concurrent quota sync never loses its
            // own fields; only the usage-sync fields are updated here.
            if let Ok(outcome) = &result {
                let mut persisted = quota_sync::SyncSettings::load();
                if persisted.gist_id.trim().is_empty() && !outcome.gist_id.trim().is_empty() {
                    persisted.gist_id = outcome.gist_id.clone();
                }
                persisted.last_usage_sync_ms = outcome.synced_at_ms;
                let _ = persisted.save();
            }
            let _ = tx.send(Msg::UsageSync(result));
        });
    }

    // -------------------------------------------------------------- router
    fn router_config_for_run(&self) -> RouterConfig {
        let mut cfg = self.router_cfg.clone();
        cfg.edition = self.edition.as_str().to_string();
        cfg.custom_dir = self.custom_dir_opt().unwrap_or_default();
        cfg
    }

    fn persist_router_config(&mut self) {
        self.router_cfg.edition = self.edition.as_str().to_string();
        self.router_cfg.custom_dir = self.custom_dir_opt().unwrap_or_default();
        if let Err(e) = self.router_cfg.save() {
            // Never fail silently: an unwritable app folder used to drop the
            // routing mode and monitor setting on every launch.
            let msg = format!(
                "Router settings could not be saved ({e}). Changes apply to this session only."
            );
            if self.router_error.as_deref() != Some(msg.as_str()) {
                self.router_error = Some(msg.clone());
                self.push_log(&msg);
            }
        }
        if let Ok(mut shared) = self.shared_cfg.lock() {
            *shared = self.router_cfg.clone();
        }
    }

    pub(super) fn save_router_settings(&mut self) {
        self.router_cfg.edition = self.edition.as_str().to_string();
        self.router_cfg.custom_dir = self.custom_dir_opt().unwrap_or_default();
        if let Ok(value) = serde_json::to_value(&self.router_cfg) {
            self.router_cfg = RouterConfig::from_dict(&value);
        }
        self.persist_router_config();
        if !self.router_cfg.mode_is_credit() {
            let edition = self.router_cfg.edition_value();
            let custom = self.router_cfg.custom_dir_opt().map(str::to_string);
            let model = self.router_cfg.model.clone();
            self.clear_credit_cap_marks(edition, custom.as_deref(), &model);
        }
        self.recompute_header_model();
        self.push_log("Router settings saved.");
        self.push_toast(ToastKind::Success, "Settings saved", "");
    }

    /// Clear the credit-mode cap marks Quest wrote for `model_key` on every
    /// saved account. Used when leaving credit mode or changing the tracked
    /// model, so the client does not keep treating a free line as used up.
    fn clear_credit_cap_marks(&mut self, edition: Edition, custom: Option<&str>, model_key: &str) {
        let Some((free_id, _)) = quota::paid_line_for_model(model_key, edition, custom) else {
            return;
        };
        let ep = paths::resolve_edition_with_custom(edition, custom);
        let saved = accounts::get_saved_accounts(edition, custom);
        let mut cleared = 0usize;
        for acc in saved {
            if let Ok(true) =
                crate::client_state::clear_paid_line_cap(&ep.root, &acc.uid, &free_id)
            {
                cleared += 1;
            }
        }
        if cleared > 0 {
            self.push_log(format!(
                "Cleared {cleared} credit-mode cap mark(s) for {free_id}."
            ));
        }
    }

    /// Evaluate quotas without switching (safe status refresh).
    pub(super) fn refresh_router_status(&mut self) {
        if self.is_busy("router") {
            return;
        }
        self.last_router_refresh = Instant::now();
        self.set_busy("router", true);
        let cfg = self.router_config_for_run();
        self.spawn(move |tx| {
            let mut router = AccountRouter::new(cfg);
            let decision = router.evaluate();
            let accounts = router.accounts();
            let logs = router.take_logs();
            if !logs.is_empty() {
                let _ = tx.send(Msg::RouterLogs(logs));
            }
            let _ = tx.send(Msg::RouterAccounts(accounts));
            let _ = tx.send(Msg::RouterDecision(decision));
        });
    }

    /// Push the current UI router settings to the running monitor thread.
    /// Returns true when something changed (the monitor re-checks at once).
    pub(super) fn sync_shared_router_config(&mut self) -> bool {
        let cfg = self.router_config_for_run();
        let previous = {
            let Ok(mut shared) = self.shared_cfg.lock() else {
                return false;
            };
            if *shared == cfg {
                return false;
            }
            let prev = shared.clone();
            *shared = cfg.clone();
            prev
        };
        // Leaving credit mode, or switching the tracked model, must not leave
        // the client thinking a free line is used up on saved accounts.
        let prev_custom = previous.custom_dir_opt().map(str::to_string);
        let cur_custom = cfg.custom_dir_opt().map(str::to_string);
        if !cfg.mode_is_credit() {
            self.clear_credit_cap_marks(
                cfg.edition_value(),
                cur_custom.as_deref(),
                &cfg.model,
            );
        }
        if previous.mode != cfg.mode
            || previous.model != cfg.model
            || previous.edition != cfg.edition
            || previous.custom_dir != cfg.custom_dir
        {
            self.clear_credit_cap_marks(
                previous.edition_value(),
                prev_custom.as_deref(),
                &previous.model,
            );
        }
        self.recompute_header_model();
        true
    }

    /// Run one full router cycle (may switch accounts unless dry-run is on).
    pub(super) fn check_now(&mut self) {
        // The monitor thread keeps its own config copy; make sure a manual
        // check uses the model/mode currently selected in the UI.
        self.sync_shared_router_config();
        if self.monitor_running {
            if let Some(cmd) = &self.monitor_cmd {
                let _ = cmd.send(MonitorCmd::CheckNow);
                self.push_log("Asked the router monitor to check now.");
            }
            return;
        }
        if self.is_busy("checknow") {
            return;
        }
        self.set_busy("checknow", true);
        let cfg = self.router_config_for_run();
        self.spawn(move |tx| {
            let mut router = AccountRouter::new(cfg);
            let decision = router.run_once();
            let accounts = router.accounts();
            let logs = router.take_logs();
            if !logs.is_empty() {
                let _ = tx.send(Msg::RouterLogs(logs));
            }
            let _ = tx.send(Msg::RouterAccounts(accounts));
            let _ = tx.send(Msg::RouterDecision(decision));
        });
    }

    pub(super) fn start_monitor(&mut self) {
        if self.monitor_running {
            return;
        }
        self.router_cfg = self.router_config_for_run();
        self.router_cfg.resume_monitor = true;
        self.persist_router_config();
        let (cmd_tx, cmd_rx) = mpsc::channel::<MonitorCmd>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let shared = self.shared_cfg.clone();
        let tx = self.tx.clone();
        let cfg = self.router_cfg.clone();
        self.monitor_cmd = Some(cmd_tx);
        self.monitor_stop = Some(stop);
        self.monitor_running = true;
        self.push_log(if self.router_cfg.mode_is_credit() {
            "Router monitor started. Watching paid-credit exhaustion..."
        } else {
            "Router monitor started. Watching the free-model quota..."
        });
        self.push_toast(
            ToastKind::Info,
            "Router monitor started",
            if self.router_cfg.mode_is_credit() {
                "Watching the paid model for credit-exhaustion errors."
            } else {
                "Watching the selected free model for quota errors."
            });
        thread::spawn(move || {
            let mut router = AccountRouter::new(cfg);
            let mut last_key = String::new();
            let mut last_check = Instant::now() - Duration::from_secs(3600);
            let mut last_sync = Instant::now() - Duration::from_secs(3600);
            let mut pending_check = true;
            while !stop_thread.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok(shared_cfg) = shared.lock() {
                    if router.config != *shared_cfg {
                        router.config = shared_cfg.clone();
                        pending_check = true;
                    }
                }
                while let Ok(cmd) = cmd_rx.try_recv() {
                    match cmd {
                        MonitorCmd::CheckNow => {
                            // A manual check must use a fresh credit balance.
                            router.invalidate_credit_cache();
                            pending_check = true;
                        }
                        MonitorCmd::Stop => {
                            stop_thread.store(true, std::sync::atomic::Ordering::Relaxed)
                        }
                    }
                }
                if stop_thread.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                if last_sync.elapsed() >= Duration::from_secs(300) {
                    last_sync = Instant::now();
                    let mut sync_settings = quota_sync::SyncSettings::load();
                    if sync_settings.enabled {
                        let edition = router.config.edition_value();
                        let custom = router.config.custom_dir_opt().map(str::to_string);
                        match quota_sync::sync_once(edition, custom.as_deref(), &mut sync_settings)
                        {
                            Ok(outcome) => {
                                let _ = sync_settings.save();
                                let _ = tx.send(Msg::QuotaSync(Ok(outcome)));
                            }
                            Err(err) => {
                                sync_settings.last_error = err.clone();
                                let _ = sync_settings.save();
                                let _ = tx.send(Msg::QuotaSync(Err(err)));
                            }
                        }
                    }
                }
                let key = router.watch_key().unwrap_or_default();
                let key_changed = router.config.instant_trigger && key != last_key;
                let due = last_check.elapsed()
                    >= Duration::from_secs(router.config.poll_interval_sec.max(10));
                if pending_check || key_changed || due {
                    last_key = key;
                    last_check = Instant::now();
                    pending_check = false;
                    let decision = router.run_once();
                    if router.config.instant_trigger
                        && !router.config.dry_run
                        && decision
                            .get("action")
                            .and_then(Value::as_str)
                            .is_some_and(|a| {
                                a == "switch" || a == "use_credit" || a == "use_free"
                            })
                        && decision
                            .get("switch_ok")
                            .and_then(Value::as_bool)
                            .unwrap_or(true)
                    {
                        // A performed switch/credit fallback changes the watcher
                        // key on purpose; refresh it so it does not trigger a
                        // redundant follow-up check.
                        last_key = router.watch_key().unwrap_or_default();
                    }
                    let accounts = router.accounts();
                    let logs = router.take_logs();
                    if !logs.is_empty() {
                        let _ = tx.send(Msg::RouterLogs(logs));
                    }
                    let _ = tx.send(Msg::RouterAccounts(accounts));
                    let _ = tx.send(Msg::RouterDecision(decision));
                }
                thread::sleep(Duration::from_millis(100));
            }
            let _ = tx.send(Msg::MonitorState);
        });
    }

    pub(super) fn stop_monitor(&mut self) {
        if let Some(stop) = &self.monitor_stop {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(cmd) = &self.monitor_cmd {
            let _ = cmd.send(MonitorCmd::Stop);
        }
        self.monitor_running = false;
        self.monitor_cmd = None;
        self.monitor_stop = None;
        self.router_cfg.resume_monitor = false;
        self.persist_router_config();
        self.push_log("Router monitor stopped.");
        self.push_toast(
            ToastKind::Info,
            "Router monitor stopped",
            "Auto-start on next launch is now off.");
    }

    pub(super) fn refresh_credits(&mut self, checkin: bool) {
        if self.is_busy("credits") || self.is_busy("checkin") {
            return;
        }
        let key = if checkin { "checkin" } else { "credits" };
        self.set_busy(key, true);
        let edition = self.edition;
        let custom = self.custom_dir_opt();
        self.spawn(move |tx| {
            let saved = accounts::get_saved_accounts(edition, custom.as_deref());
            if saved.is_empty() {
                let _ = tx.send(Msg::Log(
                    "No saved accounts were found for credit checks.".to_string(),
                ));
                let _ = tx.send(Msg::Credits(Vec::new()));
                return;
            }
            let mut client = CreditsClient::new(edition, custom.as_deref());
            let results = if checkin {
                client.checkin_all(&saved)
            } else {
                client.fetch_balances(&saved)
            };
            let _ = tx.send(Msg::Credits(results));
        });
    }

    // ---------------------------------------------------------- header model
    /// Probe what the header shows: the live composer model (debug port
    /// reachable), or the account's latest conversation from the database.
    pub(super) fn refresh_header_probe(&mut self) {
        if self.is_busy("header_probe") {
            return;
        }
        self.set_busy("header_probe", true);
        self.last_header_probe = Instant::now();
        let edition = self.edition;
        let custom = self.custom_dir_opt();
        let uid = self.current_account_uid();
        let port = self.router_cfg.debug_port;
        let client_running = self.process_running;
        self.spawn(move |tx| {
            let latest = crate::header_model::latest_conversation(&uid, edition, custom.as_deref());
            let live = if client_running {
                client_control::probe_composer_model(port).map(|state| {
                    crate::header_model::LiveComposer {
                        conversation_id: state.conversation_id,
                        model: state.model,
                        runtime: state.runtime,
                        streaming: state.streaming,
                    }
                })
            } else {
                None
            };
            let mut live_title = String::new();
            if let Some(open) = live.as_ref() {
                let id = open.conversation_id.as_str();
                if !id.is_empty() && latest.as_ref().map(|row| row.id.as_str()) != Some(id) {
                    if let Some(row) =
                        crate::router::fetch_session(id, &uid, edition, custom.as_deref())
                    {
                        live_title = json_text(&row, "title");
                    }
                }
            }
            let _ = tx.send(Msg::HeaderProbe(Box::new(crate::header_model::HeaderProbe {
                live,
                latest,
                live_title,
            })));
        });
    }

    /// Recompute the header model block from the last probe, the current
    /// account's credits and the router's account snapshot.
    pub(super) fn recompute_header_model(&mut self) {
        let edition = self.edition;
        let custom = self.custom_dir_opt();
        let ep = paths::resolve_edition_with_custom(edition, custom.as_deref());
        let uid = self.current_account_uid();
        self.header_uid = uid.clone();
        let credit = self.credits.iter().find(|c| c.uid == uid);
        let snapshot = self.router_accounts.iter().find(|a| a.uid == uid);
        let model = crate::header_model::resolve(&crate::header_model::HeaderInputs {
            edition,
            custom_dir: custom.as_deref(),
            root: &ep.root,
            account_uid: &uid,
            probe: &self.header_probe,
            router_model: &self.router_cfg.model,
            router_credit_mode: self.router_cfg.mode_is_credit(),
            credits: crate::header_model::credit_info(credit),
            snapshot,
            dry_run: self.router_cfg.dry_run,
            switching: self.is_busy("header_switch"),
            now_ms: session::now_ms() as f64,
        });
        self.header_model = Some(model);
    }

    /// Press the header's switch button: move the shown conversation from the
    /// free model to paid credits or back. Runs on a worker thread because it
    /// restarts WorkBuddy.
    pub(super) fn switch_header_model(&mut self, to_paid: bool) {
        if self.is_busy("header_switch") {
            return;
        }
        let Some(model) = self.header_model.clone() else {
            return;
        };
        if !model.can_switch() {
            if let Some(reason) = &model.blocked {
                self.push_toast(ToastKind::Info, "Cannot switch model", truncate(reason, 90));
            }
            return;
        }
        let session_id = model.session_id.clone();
        let target_id = model.target_id.clone();
        let target_name = model.target_name.clone();
        let cfg = self.router_config_for_run();
        self.set_busy("header_switch", true);
        self.recompute_header_model();
        self.push_log(if to_paid {
            format!(
                "Switching conversation {} to {target_name} using paid credits...",
                short_id(&session_id)
            )
        } else {
            format!(
                "Switching conversation {} back to {target_name} free quota...",
                short_id(&session_id)
            )
        });
        self.spawn(move |tx| {
            let mut router = AccountRouter::new(cfg);
            let (ok, message) =
                router.switch_conversation_side(to_paid, &target_id, &target_name, &session_id);
            for line in router.take_logs() {
                let _ = tx.send(Msg::Log(line));
            }
            let _ = tx.send(Msg::HeaderSwitchDone {
                to_paid,
                ok,
                message,
            });
        });
    }

    /// Refresh only the current account's credit balance for the header.
    pub(super) fn refresh_current_credit(&mut self) {
        if self.is_busy("credit_one") || self.is_busy("credits") || self.is_busy("checkin") {
            return;
        }
        let uid = self.current_account_uid();
        if uid.is_empty() {
            return;
        }
        self.last_credit_refresh = Instant::now();
        self.last_credit_uid = uid.clone();
        self.set_busy("credit_one", true);
        let edition = self.edition;
        let custom = self.custom_dir_opt();
        self.spawn(move |tx| {
            let saved = accounts::get_saved_accounts(edition, custom.as_deref());
            let Some(account) = saved.into_iter().find(|a| a.uid == uid) else {
                let _ = tx.send(Msg::CreditOne(None));
                return;
            };
            let mut client = CreditsClient::new(edition, custom.as_deref());
            let credit = client.fetch_balances(&[account]).into_iter().next();
            let _ = tx.send(Msg::CreditOne(credit.map(Box::new)));
        });
    }

    /// Persist the cross-device quota sync settings.
    pub(super) fn save_quota_sync_settings(&mut self) {
        if let Err(e) = self.quota_sync.save() {
            let msg = format!("Could not save quota sync settings: {e}");
            self.push_log(&msg);
            self.router_error = Some(msg);
        }
    }

    /// Merge local quota caps with the shared GitHub Gist (network + gh CLI).
    pub(super) fn refresh_quota_sync(&mut self, manual: bool) {
        if self.is_busy("quota_sync") {
            return;
        }
        if !self.quota_sync.enabled && !manual {
            return;
        }
        self.set_busy("quota_sync", true);
        let edition = self.edition;
        let custom = self.custom_dir_opt();
        let mut settings = self.quota_sync.clone();
        self.spawn(move |tx| {
            let result = quota_sync::sync_once(edition, custom.as_deref(), &mut settings);
            match &result {
                Ok(_) => {
                    let _ = settings.save();
                }
                Err(err) => {
                    settings.last_error = err.clone();
                    let _ = settings.save();
                }
            }
            let _ = tx.send(Msg::QuotaSync(result));
        });
    }

    // ----------------------------------------------------------- prompt queue
    /// Composer document trimmed for queueing: the document's outer whitespace
    /// is trimmed, whitespace-only text runs between chips are dropped, and
    /// adjacent text runs are joined.  The chip order is preserved exactly.
    pub(super) fn normalized_queue_segments(&self) -> Vec<prompt_queue::Segment> {
        let n = self.queue_segments.len();
        let mut out: Vec<prompt_queue::Segment> = Vec::new();
        for (i, seg) in self.queue_segments.iter().enumerate() {
            match seg {
                prompt_queue::Segment::Text { text } => {
                    let mut t = text.as_str();
                    if i == 0 {
                        t = t.trim_start();
                    }
                    if i + 1 == n {
                        t = t.trim_end();
                    }
                    if t.is_empty() {
                        continue;
                    }
                    match out.last_mut() {
                        Some(prompt_queue::Segment::Text { text: prev }) => prev.push_str(t),
                        _ => out.push(prompt_queue::Segment::text(t)),
                    }
                }
                other => out.push(other.clone()),
            }
        }
        out
    }

    /// Empty the composer (segments and caret).
    pub(super) fn reset_queue_draft(&mut self) {
        self.queue_segments = vec![prompt_queue::Segment::text(String::new())];
        self.queue_editor = rich_input::EditorState::default();
    }

    /// Insert chips (attachments / quotes) at the caret, inline in the text —
    /// exactly where WorkBuddy inserts them when you attach a file or use
    /// "Add to conversation".
    pub(super) fn insert_queue_segments(&mut self, new_segments: Vec<prompt_queue::Segment>) {
        if new_segments.is_empty() {
            return;
        }
        let mut caret = self.queue_editor.caret;
        for seg in new_segments {
            caret = rich_input::insert_chip(&mut self.queue_segments, caret, seg);
        }
        self.queue_editor.caret = caret;
        self.queue_editor.drag = None;
    }

    pub(super) fn add_queue_prompt(&mut self) {
        let segments = self.normalized_queue_segments();
        if segments.is_empty() {
            return;
        }
        let preview_text = {
            let joined = segments
                .iter()
                .filter_map(|s| match s {
                    prompt_queue::Segment::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(" ");
            if joined.trim().is_empty() {
                "(attachments / quotes only)".to_string()
            } else {
                joined
            }
        };
        // Copy attached files into Quest's own folder first, so the queued
        // prompt keeps working if the original file is moved or deleted.
        let dir = prompt_queue::new_attachment_dir();
        let mut stored: Vec<prompt_queue::Segment> = Vec::new();
        let mut copy_error: Option<String> = None;
        for (k, seg) in segments.iter().enumerate() {
            match seg {
                prompt_queue::Segment::Attachment {
                    name,
                    mime,
                    size,
                    path,
                } => {
                    let dest = dir.join(format!("{}_{}", k, prompt_queue::safe_file_name(name)));
                    let copied = std::fs::create_dir_all(&dir)
                        .and_then(|_| std::fs::copy(path, &dest).map(|_| ()));
                    match copied {
                        Ok(()) => stored.push(prompt_queue::Segment::Attachment {
                            name: name.clone(),
                            mime: mime.clone(),
                            size: *size,
                            path: dest.to_string_lossy().into_owned(),
                        }),
                        Err(err) => {
                            copy_error = Some(format!("Could not copy {name} into the queue: {err}"));
                            break;
                        }
                    }
                }
                other => stored.push(other.clone()),
            }
        }
        if let Some(err) = copy_error {
            let _ = std::fs::remove_dir_all(&dir);
            self.push_toast(ToastKind::Error, "Prompt not queued", err);
            return;
        }
        let mut added: Option<String> = None;
        self.queue.update(|s| {
            added = s.add_parts(stored.clone());
        });
        let Some(id) = added else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        self.reset_queue_draft();
        let pending = self.queue.snapshot().pending_count();
        let (files, quotes) = stored.iter().fold((0usize, 0usize), |(f, q), seg| match seg {
            prompt_queue::Segment::Attachment { .. } => (f + 1, q),
            prompt_queue::Segment::Quote { .. } => (f, q + 1),
            _ => (f, q),
        });
        let mut extras: Vec<String> = Vec::new();
        if files > 0 {
            extras.push(format!("{files} file(s)"));
        }
        if quotes > 0 {
            extras.push(format!("{quotes} quoted repl{}", if quotes == 1 { "y" } else { "ies" }));
        }
        let suffix = if extras.is_empty() {
            String::new()
        } else {
            format!(" [{}]", extras.join(", "))
        };
        self.push_log(format!(
            "Queued prompt {id}{suffix}: {}",
            truncate(&preview_text, 60)
        ));
        self.push_toast(
            ToastKind::Success,
            "Prompt queued",
            format!("{pending} pending in the queue."),
        );
    }

    /// Open the native file picker for attaching text files / images.
    pub(super) fn pick_queue_files(&mut self) {
        if self.queue_files_picking {
            return;
        }
        self.queue_files_picking = true;
        self.spawn(|tx| {
            let mut picked: Vec<String> = Vec::new();
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                let script = r#"Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Title = 'Attach files to the queued prompt'; $d.Multiselect = $true; $d.Filter = 'Text and images|*.txt;*.md;*.markdown;*.csv;*.tsv;*.json;*.log;*.xml;*.yaml;*.yml;*.ini;*.cfg;*.toml;*.py;*.rs;*.go;*.js;*.ts;*.tsx;*.jsx;*.html;*.css;*.sql;*.sh;*.ps1;*.bat;*.png;*.jpg;*.jpeg;*.webp;*.gif;*.bmp|Images|*.png;*.jpg;*.jpeg;*.webp;*.gif;*.bmp|All files|*.*'; if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $d.FileNames | ForEach-Object { Write-Output $_ } }"#;
                match std::process::Command::new("powershell.exe")
                    .args([
                        "-NoProfile",
                        "-STA",
                        "-WindowStyle",
                        "Hidden",
                        "-Command",
                        script,
                    ])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output()
                {
                    Ok(out) => {
                        if out.status.success() {
                            picked = String::from_utf8_lossy(&out.stdout)
                                .lines()
                                .map(str::trim)
                                .filter(|line| !line.is_empty())
                                .map(str::to_string)
                                .collect();
                        } else {
                            let err = String::from_utf8_lossy(&out.stderr);
                            let _ = tx.send(Msg::Log(format!(
                                "File picker helper failed ({}): {}",
                                out.status,
                                err.trim()
                            )));
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Msg::Log(format!(
                            "Could not start the file picker: {err}"
                        )));
                    }
                }
            }
            let _ = tx.send(Msg::QueueFilesPicked(picked));
        });
    }

    /// Copy the draft currently in WorkBuddy's own prompt box (text,
    /// attachments, quoted replies, in the client's order) into the queue.
    pub(super) fn import_queue_prompt_from_workbuddy(&mut self) {
        if self.queue_import_busy {
            return;
        }
        self.queue_import_busy = true;
        let port = self.router_cfg.debug_port;
        self.spawn(move |tx| {
            let result = client_control::take_composer_draft(port);
            let _ = tx.send(Msg::QueueDraftImported(result));
        });
    }

    /// Paste one queued prompt into WorkBuddy's prompt box WITHOUT sending it,
    /// so it can be edited in the client (attachments and quotes included).
    pub(super) fn paste_queue_item_to_workbuddy(&mut self, id: &str) {
        if self.queue_paste_busy {
            return;
        }
        let Some(item) = self
            .queue
            .snapshot()
            .items
            .into_iter()
            .find(|i| i.id == id)
        else {
            return;
        };
        self.queue_paste_busy = true;
        let port = self.router_cfg.debug_port;
        let item_id = item.id.clone();
        self.push_log(format!(
            "Pasting queued prompt {item_id} into WorkBuddy's prompt box (not sent)..."
        ));
        self.spawn(move |tx| {
            let outcome = if let Some(raw) = item.raw_draft.clone() {
                client_control::paste_raw_draft(&raw, port, 60.0)
            } else {
                match prompt_queue::outgoing_parts(&item) {
                    Ok(parts) => client_control::paste_parts(&parts, port, 60.0),
                    Err(err) => (false, err),
                }
            };
            let result = if outcome.0 { Ok(outcome.1) } else { Err(outcome.1) };
            let _ = tx.send(Msg::QueuePasted {
                id: item_id,
                result,
            });
        });
    }

    /// Read the replies rendered in the open WorkBuddy chat for "Add to conversation".
    pub(super) fn refresh_queue_quotes(&mut self) {
        if self.queue_quote_loading {
            return;
        }
        self.queue_quote_loading = true;
        self.queue_quote_error = None;
        let port = self.router_cfg.debug_port;
        self.spawn(move |tx| {
            let result = client_control::probe_messages(port, 40);
            let _ = tx.send(Msg::QueueQuoteCandidates(result));
        });
    }

    pub(super) fn add_queue_quote(&mut self, message: &client_control::ConversationMessage) {
        let seg = prompt_queue::Segment::Quote {
            message_id: message.message_id.clone(),
            exact: message.text.clone(),
            start: Some(message.start),
            end: Some(message.end),
            conversation_id: self.queue_quote_conversation.clone(),
        };
        self.insert_queue_segments(vec![seg]);
        self.queue_quote_open = false;
        self.push_log(format!(
            "Quoted a reply in the queued prompt: {}",
            truncate(&message.preview, 70)
        ));
    }

    /// "Add to conversation": quote the text currently selected in the open
    /// WorkBuddy reply. Falls back to the reply picker when nothing is selected
    /// in a reply (or the debug port is unreachable).
    pub(super) fn quote_from_workbuddy(&mut self) {
        if self.queue_quote_loading {
            return;
        }
        self.queue_quote_loading = true;
        self.queue_quote_error = None;
        let port = self.router_cfg.debug_port;
        self.spawn(move |tx| {
            let result = client_control::probe_selection(port);
            let _ = tx.send(Msg::QueueSelection(result));
        });
    }

    pub(super) fn start_queue(&mut self) {
        if self.queue.is_running() {
            return;
        }
        let has_active = self.queue.snapshot().active().is_some();
        if has_active {
            self.queue.update(|s| {
                s.paused = false;
                s.pause_reason.clear();
            });
        } else {
            self.queue.update(|s| s.reset_for_start());
        }
        let edition = self.edition;
        let custom = self.custom_dir_opt();
        let port = self.router_cfg.debug_port;
        prompt_queue::start_worker(
            self.queue.clone(),
            edition,
            custom,
            port,
            self.queue_tx.clone(),
        );
    }

    pub(super) fn pause_queue(&mut self) {
        self.queue.update(|s| {
            s.paused = true;
            s.pause_reason = "Paused by you.".to_string();
        });
        self.push_log("Prompt queue paused.");
    }

    pub(super) fn resume_queue(&mut self) {
        self.queue.update(|s| {
            s.paused = false;
            s.pause_reason.clear();
        });
        self.push_log("Prompt queue resumed.");
        if !self.queue.is_running() {
            self.start_queue();
        }
    }

    pub(super) fn stop_queue(&mut self) {
        prompt_queue::stop_worker(&self.queue);
        self.push_log("Stopping the prompt queue...");
    }

    /// Restart WorkBuddy with the automation debug port (and reopen the
    /// queue's conversation) so the prompt queue can drive the client.
    ///
    /// When Quest itself lives inside WorkBuddy's job object (it was started
    /// from WorkBuddy or its terminal), killing the client would also kill
    /// Quest before it can relaunch the client. In that case the restart is
    /// handed to a detached copy of Quest, which performs it safely.
    pub(super) fn restart_client_with_automation(&mut self) {
        if self.is_busy("client_automation")
            || self.is_busy("process_restart")
            || self.is_busy("process_launch")
        {
            return;
        }
        self.queue_confirm_restart = false;
        if process::shares_workbuddy_job() {
            if process::relaunch_detached_for_client_restart() {
                self.push_log(
                    "Quest shares WorkBuddy's job object here; handing the restart to a detached copy of Quest...",
                );
                thread::sleep(Duration::from_millis(120));
                std::process::exit(0);
            }
            if process::running_in_kill_on_close_job() {
                // Killing WorkBuddy would close the job and take Quest with it
                // before the client could be launched again.
                let msg = "Quest is running inside WorkBuddy's job object and could not detach itself, so restarting the client from here would close both apps. Open Quest from its shortcut or launcher, or start WorkBuddy with automation manually, then try again.";
                self.push_log(msg);
                self.push_toast(ToastKind::Error, "Restart skipped", msg);
                return;
            }
        }
        self.set_busy("client_automation", true);
        let session_id = self.queue.snapshot().session_id;
        let edition = self.edition;
        let port = self.router_cfg.debug_port;
        self.push_log("Restarting WorkBuddy with the automation debug port...");
        self.spawn(move |tx| {
            let (ok, summary) =
                process::restart_client_with_automation(&session_id, edition.as_str(), port);
            let _ = tx.send(Msg::TaskDone {
                key: "client_automation".into(),
                ok,
                summary,
            });
        });
    }

    // ------------------------------------------------------------- session
    pub(super) fn refresh_sessions(&mut self) {
        if self.is_busy("sessions") {
            return;
        }
        self.set_busy("sessions", true);
        let edition = self.sess_from;
        let custom = self.edition_custom(edition);
        let to = self.sess_to;
        let to_custom = self.edition_custom(to);
        self.spawn(move |tx| {
            let rows = accounts::get_sessions(edition, custom.as_deref(), "");
            let _ = tx.send(Msg::Sessions(rows));
            let targets = accounts::get_saved_accounts(to, to_custom.as_deref());
            let _ = tx.send(Msg::SessionTargets(targets));
        });
    }

    pub(super) fn refresh_session_targets(&mut self) {
        let to = self.sess_to;
        let custom = self.edition_custom(to);
        self.spawn(move |tx| {
            let targets = accounts::get_saved_accounts(to, custom.as_deref());
            let _ = tx.send(Msg::SessionTargets(targets));
        });
    }

    pub(super) fn refresh_preview(&mut self) {
        let Some(sid) = self.sess_selected.clone() else {
            self.sess_preview = None;
            return;
        };
        let from = self.sess_from;
        let to = self.sess_to;
        let from_custom = self.edition_custom(from);
        let to_custom = self.edition_custom(to);
        self.spawn(move |tx| {
            let src_ep = paths::resolve_edition_with_custom(from, from_custom.as_deref());
            let dst_ep = paths::resolve_edition_with_custom(to, to_custom.as_deref());
            let Some(row) = session::fetch_session_row(&src_ep, &sid) else {
                let _ = tx.send(Msg::Log(format!(
                    "Session {} was not found in the source edition.",
                    short_id(&sid)
                )));
                return;
            };
            let info = session::collect_info(&src_ep, &row, true);
            let same_edition = src_ep.db == dst_ep.db;
            let target_row = if same_edition {
                None
            } else {
                session::fetch_session_row(&dst_ep, &sid)
            };
            let title = info.title.trim().to_string();
            let title_clash = if same_edition || title.is_empty() {
                None
            } else {
                session::list_sessions(&dst_ep, None).into_iter().find(|r| {
                    let rid = crate::db::json_str(r, "id");
                    let ct = crate::db::json_str(r, "custom_title");
                    let rt = if ct.trim().is_empty() {
                        crate::db::json_str(r, "title")
                    } else {
                        ct
                    };
                    rid != sid && rt.trim() == title
                })
            };
            let _ = tx.send(Msg::SessionPreview {
                info: Box::new(info),
                target_row,
                title_clash,
            });
        });
    }

    /// Keep a valid selection in the filtered session list, preferring the
    /// first matching row (matches the Python GUI's auto-select behaviour).
    pub(super) fn ensure_session_selection(&mut self) {
        let filtered = filtered_sessions(&self.sessions, &self.sess_query);
        let current_valid = self
            .sess_selected
            .as_deref()
            .map(|sid| filtered.iter().any(|row| json_text(row, "id") == sid))
            .unwrap_or(false);
        if current_valid {
            return;
        }
        self.sess_confirm = false;
        if let Some(first) = filtered.first() {
            let sid = json_text(first, "id");
            self.sess_selected = Some(sid);
            self.sess_preview = None;
            self.refresh_preview();
        } else {
            self.sess_selected = None;
            self.sess_preview = None;
        }
    }

    pub(super) fn start_session_migration(&mut self) {
        if self.is_busy("session") {
            return;
        }
        let Some(sid) = self.sess_selected.clone() else {
            return;
        };
        let from = self.sess_from;
        let to = self.sess_to;
        let from_custom = self.edition_custom(from);
        let to_custom = self.edition_custom(to);
        let mode = if self.sess_copy { "copy" } else { "move" };
        let conflict = match self.sess_conflict {
            0 => "overwrite",
            1 => "newer",
            _ => "skip",
        };
        let dry_run = self.sess_dry_run;
        let target_uid = if self.sess_target_uid.is_empty() {
            None
        } else {
            Some(self.sess_target_uid.clone())
        };
        self.sess_confirm = false;
        self.set_busy("session", true);
        self.push_log(format!(
            "Starting single-session migration {} ({} mode, conflict: {}, dry-run: {})...",
            short_id(&sid),
            mode,
            conflict,
            dry_run
        ));
        self.spawn(move |tx| {
            let src_ep = paths::resolve_edition_with_custom(from, from_custom.as_deref());
            let dst_ep = paths::resolve_edition_with_custom(to, to_custom.as_deref());
            let mut log = |line: &str| {
                let _ = tx.send(Msg::Log(line.to_string()));
            };
            match session::do_migrate(
                &src_ep,
                &dst_ep,
                &sid,
                mode,
                conflict,
                dry_run,
                target_uid.as_deref(),
                None,
                &mut log,
            ) {
                Ok(()) => {
                    if dry_run {
                        let _ = tx.send(Msg::TaskDone {
                            key: "session_dry".into(),
                            ok: true,
                            summary: "Pre-check (dry run) completed; nothing was changed."
                                .to_string(),
                        });
                    } else {
                        let _ = tx.send(Msg::TaskDone {
                            key: "session".into(),
                            ok: true,
                            summary: "Single session migration completed.".to_string(),
                        });
                    }
                }
                Err(e) => {
                    let key = if dry_run { "session_dry" } else { "session" };
                    let _ = tx.send(Msg::TaskDone {
                        key: key.into(),
                        ok: false,
                        summary: format!("Session migration failed: {e}"),
                    });
                }
            }
        });
    }

    // ---------------------------------------------------------------- tasks
    pub(super) fn refresh_tasks(&mut self) {
        if self.is_busy("tasks") {
            return;
        }
        self.set_busy("tasks", true);
        let edition = self.edition;
        let custom = self.custom_dir_opt();
        self.spawn(move |tx| {
            let rows = accounts::get_tasks(edition, custom.as_deref());
            let sessions = accounts::get_sessions(edition, custom.as_deref(), "");
            let _ = tx.send(Msg::Tasks { rows, sessions });
        });
    }

    pub(super) fn restore_tasks(&mut self) {
        if self.is_busy("restore") {
            return;
        }
        self.confirm_restore = false;
        let target = if self.task_target.is_empty() {
            None
        } else {
            Some(self.task_target.clone())
        };
        let edition = self.edition;
        let custom = self.custom_dir_opt();
        self.set_busy("restore", true);
        self.spawn(move |tx| {
            let ep = paths::resolve_edition_with_custom(edition, custom.as_deref());
            let mut log = |line: &str| {
                let _ = tx.send(Msg::Log(line.to_string()));
            };
            match migrate::restore_tasks(&ep, target.as_deref(), &mut log) {
                Ok(summary) => {
                    let _ = tx.send(Msg::TaskDone {
                        key: "restore".into(),
                        ok: true,
                        summary: format!(
                            "Tasks restore completed: {} task(s) written into session {}.",
                            summary.restored_count,
                            short_id(&summary.current_session_id)
                        ),
                    });
                }
                Err(e) => {
                    let _ = tx.send(Msg::TaskDone {
                        key: "restore".into(),
                        ok: false,
                        summary: format!("Tasks restore failed: {e}"),
                    });
                }
            }
        });
    }

    pub(super) fn generate_task_commands(&mut self) {
        if self.is_busy("commands") {
            return;
        }
        let target = if self.task_target.is_empty() {
            None
        } else {
            Some(self.task_target.clone())
        };
        let edition = self.edition;
        let custom = self.custom_dir_opt();
        self.set_busy("commands", true);
        self.spawn(move |tx| {
            let ep = paths::resolve_edition_with_custom(edition, custom.as_deref());
            match migrate::generate_task_create_commands(&ep, target.as_deref()) {
                Ok(cmds) => {
                    let _ = tx.send(Msg::TaskCommands(cmds));
                }
                Err(e) => {
                    let _ = tx.send(Msg::TaskDone {
                        key: "commands".into(),
                        ok: false,
                        summary: format!("Could not generate commands: {e}"),
                    });
                }
            }
        });
    }

    // -------------------------------------------------------------- backups
    pub(super) fn refresh_backups(&mut self) {
        if self.is_busy("backups") {
            return;
        }
        self.set_busy("backups", true);
        let edition = self.edition;
        let custom = self.custom_dir_opt();
        self.spawn(move |tx| {
            let rows = accounts::get_backups(Some(edition), custom.as_deref());
            let _ = tx.send(Msg::Backups(rows));
        });
    }

    pub(super) fn edition_for_backup(&self, row: &BackupRow) -> Edition {
        let path = std::path::Path::new(&row.path);
        for ed in [Edition::Intl, Edition::Domestic] {
            if path.starts_with(paths::resolve_edition(ed).backup_dir) {
                return ed;
            }
        }
        self.edition
    }

    pub(super) fn rollback_selected(&mut self) {
        if self.is_busy("rollback") {
            return;
        }
        let Some(row) = self
            .backups
            .iter()
            .find(|b| Some(&b.tag) == self.backup_selected.as_ref())
            .cloned()
        else {
            return;
        };
        self.confirm_rollback = false;
        let full = self.rollback_full;
        let is_session = row.kind.starts_with("session");
        let edition = self.edition_for_backup(&row);
        let custom = self.custom_dir_opt();
        self.set_busy("rollback", true);
        self.push_log(format!("Starting rollback for backup {}...", row.tag));
        self.spawn(move |tx| {
            let mut log = |line: &str| {
                let _ = tx.send(Msg::Log(line.to_string()));
            };
            let result = if is_session {
                session::rollback_session(&row.tag, None, full, &mut log)
            } else {
                let ep = paths::resolve_edition_with_custom(edition, custom.as_deref());
                migrate::rollback_account(&ep, &row.tag, &mut log)
            };
            match result {
                Ok(()) => {
                    let _ = tx.send(Msg::TaskDone {
                        key: "rollback".into(),
                        ok: true,
                        summary: format!("Rollback completed for backup {}.", row.tag),
                    });
                }
                Err(e) => {
                    let _ = tx.send(Msg::TaskDone {
                        key: "rollback".into(),
                        ok: false,
                        summary: format!("Rollback failed: {e}"),
                    });
                }
            }
        });
    }

    // ---------------------------------------------------------------- merge
    pub(super) fn switch_active_account(&mut self, uid: &str) {
        if self.is_busy("switch") {
            return;
        }
        self.set_busy("switch", true);
        let uid = uid.to_string();
        let edition = self.edition;
        let custom = self.custom_dir_opt();
        self.push_log(format!(
            "Switching active WorkBuddy login to {}...",
            short_id(&uid)
        ));
        self.spawn(move |tx| {
            let (ok, msg) = accounts::switch_active_account(uid.as_str(), edition, custom.as_deref(), true);
            let _ = tx.send(Msg::TaskDone {
                key: "switch".into(),
                ok,
                summary: msg,
            });
        });
    }

    pub(super) fn save_account_label(&mut self, uid: &str) {
        let label = self.label_value.trim().to_string();
        accounts::set_account_label(uid, &label);
        let summary = if label.is_empty() {
            format!("Cleared label for {}.", short_id(uid))
        } else {
            format!("Label saved for {}: {label}", short_id(uid))
        };
        self.push_log(summary);
        self.push_toast(ToastKind::Success, "Account label saved", "");
        self.refresh_diagnostics();
    }

    pub(super) fn start_account_merge(&mut self) {
        if self.is_busy("merge") {
            return;
        }
        self.confirm_merge = false;
        let source = self.merge_source.clone();
        let target = self.merge_target.clone();
        let reset = self.reset_mapping;
        let edition = self.edition;
        let custom = self.custom_dir_opt();
        self.set_busy("merge", true);
        self.push_log(format!(
            "Starting full account merge {} -> {}...",
            short_id(&source),
            short_id(&target)
        ));
        self.spawn(move |tx| {
            let ep = paths::resolve_edition_with_custom(edition, custom.as_deref());
            let mut log = |line: &str| {
                let _ = tx.send(Msg::Log(line.to_string()));
            };
            match migrate::run_account_migration(&ep, &source, &target, reset, &mut log) {
                Ok(summary) => {
                    let msg = format!(
                        "Full account merge completed: {} session(s), {} group(s), {} cloud mapping(s) removed. Backup: {}",
                        summary.migrated_sessions,
                        summary.migrated_spaces,
                        summary.cloud_mappings_deleted,
                        summary.backup_tag
                    );
                    let _ = tx.send(Msg::TaskDone {
                        key: "merge".into(),
                        ok: true,
                        summary: msg,
                    });
                }
                Err(e) => {
                    let _ = tx.send(Msg::TaskDone {
                        key: "merge".into(),
                        ok: false,
                        summary: format!("Account merge failed: {e}"),
                    });
                }
            }
        });
    }

    pub(super) fn repair_groups(&mut self) {
        if self.is_busy("repair") {
            return;
        }
        self.confirm_repair = false;
        let target = self.merge_target.clone();
        let edition = self.edition;
        let custom = self.custom_dir_opt();
        self.set_busy("repair", true);
        self.spawn(move |tx| {
            let ep = paths::resolve_edition_with_custom(edition, custom.as_deref());
            let mut log = |line: &str| {
                let _ = tx.send(Msg::Log(line.to_string()));
            };
            match migrate::repair_groups(&ep, &target, &mut log) {
                Ok((groups, owners, merged_groups, merged_sessions)) => {
                    let _ = tx.send(Msg::TaskDone {
                        key: "repair".into(),
                        ok: true,
                        summary: format!(
                            "Group repair completed: {groups} group(s) adopted from {owners} account(s), {merged_groups} duplicate Group(s) merged ({merged_sessions} session(s) moved)."
                        ),
                    });
                }
                Err(e) => {
                    let _ = tx.send(Msg::TaskDone {
                        key: "repair".into(),
                        ok: false,
                        summary: format!("Group repair failed: {e}"),
                    });
                }
            }
        });
    }

    // --------------------------------------------------- process lifecycle
    fn start_process_action(&mut self, action: &'static str) {
        if self.is_busy("process_launch")
            || self.is_busy("process_restart")
            || self.is_busy("process_kill")
        {
            return;
        }
        let busy_key = match action {
            "launch" => "process_launch",
            "restart" => "process_restart",
            _ => "process_kill",
        };
        self.set_busy(busy_key, true);
        let log_line = match action {
            "launch" => "Launching WorkBuddy...",
            "restart" => "Restarting WorkBuddy...",
            _ => "Closing WorkBuddy...",
        };
        self.push_log(log_line);
        self.spawn(move |tx| {
            let (ok, summary) = match action {
                "launch" => process::launch_workbuddy("", &[], &[]),
                "restart" => process::restart_workbuddy(""),
                _ => {
                    let (killed, msg) = process::kill_workbuddy_processes();
                    let ok = killed > 0 || msg.starts_with("No running") || !msg.contains("errors");
                    (ok, msg)
                }
            };
            let _ = tx.send(Msg::ProcessDone {
                action: action.to_string(),
                ok,
                summary,
            });
        });
    }

    pub(super) fn launch_workbuddy(&mut self) {
        self.confirm_kill = false;
        self.confirm_restart = false;
        self.start_process_action("launch");
    }

    pub(super) fn restart_workbuddy(&mut self) {
        self.confirm_kill = false;
        self.confirm_restart = false;
        self.start_process_action("restart");
    }

    pub(super) fn close_workbuddy(&mut self) {
        self.confirm_kill = false;
        self.confirm_restart = false;
        self.start_process_action("kill");
    }

    // ------------------------------------------------------- folder picker
    pub(super) fn pick_custom_dir(&mut self) {
        if self.folder_picking {
            return;
        }
        self.folder_picking = true;
        self.spawn(|tx| {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                let script = r#"Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; $d.Description = 'Choose a WorkBuddy data directory'; $d.ShowNewFolderButton = $true; if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8; Write-Output $d.SelectedPath }"#;
                let picked = std::process::Command::new("powershell.exe")
                    .args([
                        "-NoProfile",
                        "-STA",
                        "-WindowStyle",
                        "Hidden",
                        "-Command",
                        script,
                    ])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output()
                    .ok()
                    .and_then(|out| {
                        if !out.status.success() {
                            return None;
                        }
                        let text = String::from_utf8_lossy(&out.stdout);
                        text.lines()
                            .rev()
                            .map(str::trim)
                            .find(|line| !line.is_empty())
                            .map(str::to_string)
                    });
                let _ = tx.send(Msg::FolderPicked(picked));
            }
            #[cfg(not(windows))]
            {
                let _ = tx.send(Msg::FolderPicked(None));
            }
        });
    }
}
