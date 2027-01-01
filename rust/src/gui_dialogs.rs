//! Dialog rendering for the egui GUI — `impl GuiApp` split out of gui.rs
//! (file-size). Ports the Tkinter dialogs of savesync/gui.py: Settings,
//! Scan results, Remove, Rename, Game exes, About, Update available /
//! ready, the Steam Cloud-style conflict resolver, the error popup, and
//! the always-on-top game-session toast viewport.

use eframe::egui;

use crate::config::FolderEntry;
use crate::games;
use crate::gui::{
    debounce_label, debounce_seconds, fmt_duration, fmt_mtime, fmt_size, open_url, pick_folder,
    period_label, readonly_values, settings_viewport_id, toast_viewport_id, GuiApp, LogTag,
    COMPARE_CHOICES, CONFLICT_CHOICES, DEBOUNCE_CHOICES_SEC, PROVIDER_CHOICES, SYNC_PERIODS_MIN,
};

impl GuiApp {
    pub(crate) fn ui_dialogs(&mut self, ctx: &egui::Context) {
        self.ui_settings(ctx);
        self.ui_scan_dialog(ctx);
        self.ui_remove_dialog(ctx);
        self.ui_rename_dialog(ctx);
        self.ui_game_exe_dialog(ctx);
        self.ui_exe_suggestion(ctx);
        self.ui_about(ctx);
        self.ui_update_dialogs(ctx);
        self.ui_conflicts_dialog(ctx);
        self.ui_error_popup(ctx);
    }

    fn ui_settings(&mut self, ctx: &egui::Context) {
        if self.settings.is_none() {
            return;
        }
        // Take the state out so the render closures never hold a borrow
        // into self while buttons mutate self.
        let Some(mut st) = self.settings.take() else {
            return;
        };
        let mut confirm = self.settings_confirm_discard;
        let mut save_clicked = false;
        let mut cancel_clicked = false;
        let mut discard_clicked = false;
        let mut keep_editing_clicked = false;
        let mut browse_local_clicked = false;
        let mut browse_root_clicked = false;
        let cfg_interval_sec = self.cfg.interval_sec;
        let cfg_snapshot = self.cfg.clone();
        let settings_error = self.settings_error.clone();
        let id = settings_viewport_id();
        // Separate OS window (not an in-window egui::Window): the dialog
        // keeps its own size no matter how small the main window is, so the
        // Save/Cancel buttons are always reachable. Centered over the main
        // window.
        let main_rect = ctx.input(|i| i.viewport().outer_rect);
        let mut builder = egui::ViewportBuilder::default()
            .with_title("Settings — Nuage")
            .with_inner_size([780.0, 700.0])
            .with_min_inner_size([620.0, 480.0])
            .with_resizable(true);
        if let Some(r) = main_rect {
            let c = r.center();
            builder = builder.with_position(egui::pos2(
                (c.x - 390.0).max(0.0),
                (c.y - 350.0).max(0.0),
            ));
        }
        ctx.show_viewport_immediate(id, builder, |ctx, _class| {
            // Route the OS close button (X) through the same unsaved-changes
            // guard as the Cancel button.
            if ctx.input(|i| i.viewport().close_requested()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                cancel_clicked = true;
            }
            // Bottom bar first: the error + Save/Cancel buttons are always
            // visible whatever the window size (the form scrolls above them).
            egui::TopBottomPanel::bottom("settings_bottom").show(ctx, |ui| {
                ui.add_space(4.0);
                if let Some(err) = &settings_error {
                    ui.label(
                        egui::RichText::new(err).color(egui::Color32::from_rgb(0xcc, 0x33, 0x33)),
                    );
                }
                if !confirm {
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() {
                            save_clicked = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel_clicked = true;
                        }
                    });
                }
                ui.add_space(4.0);
            });
            egui::CentralPanel::default().show(ctx, |ui| {
                if confirm {
                    // unsaved-changes guard — always visible above the form
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(0x45, 0x28, 0x2e))
                        .rounding(egui::Rounding::same(8.0))
                        .inner_margin(egui::Margin::same(10.0))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new("You have unsaved changes.")
                                    .strong()
                                    .color(egui::Color32::from_rgb(0xf3, 0x8b, 0xa8)),
                            );
                            ui.label("Save them before closing this window?");
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                if ui.button("Save").clicked() {
                                    save_clicked = true;
                                }
                                if ui.button("Don't save").clicked() {
                                    discard_clicked = true;
                                }
                                if ui.button("Keep editing").clicked() {
                                    keep_editing_clicked = true;
                                }
                            });
                        });
                    ui.add_space(8.0);
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        egui::Grid::new("settings_grid")
                            .num_columns(3)
                            .spacing([8.0, 6.0])
                            .show(ui, |ui| {
                                // provider
                                ui.label("Provider / rclone remote");
                                let values = readonly_values(&PROVIDER_CHOICES, &st.provider);
                                egui::ComboBox::from_id_source("provider")
                                    .selected_text(&st.provider)
                                    .width(220.0)
                                    .show_ui(ui, |ui| {
                                        for v in values {
                                            ui.selectable_value(&mut st.provider, v.clone(), v);
                                        }
                                    });
                                ui.label(
                                    egui::RichText::new("onedrive-local (recommended, no OAuth), onedrive, gdrive, dropbox, icloud, local")
                                        .weak()
                                        .small(),
                                );
                                ui.end_row();
                                // local path (only when provider == local)
                                if st.provider == "local" {
                                    ui.label("Local folder path");
                                    ui.horizontal(|ui| {
                                        ui.add(
                                            egui::TextEdit::singleline(&mut st.local_path)
                                                .desired_width(200.0),
                                        );
                                        if ui.button("Browse…").clicked() {
                                            browse_local_clicked = true;
                                        }
                                    });
                                    ui.label(
                                        egui::RichText::new(
                                            "folder on this PC / network drive used as the cloud",
                                        )
                                        .weak()
                                        .small(),
                                    );
                                    ui.end_row();
                                }
                                // cloud root folder
                                ui.label("Cloud root folder");
                                ui.add(
                                    egui::TextEdit::singleline(&mut st.remote_dir)
                                        .desired_width(220.0),
                                );
                                ui.label(
                                    egui::RichText::new("name of the root folder where your save files are stored in the cloud (e.g. 'Nuage/')")
                                        .weak()
                                        .small(),
                                );
                                ui.end_row();
                                // engine
                                ui.label("Engine");
                                ui.checkbox(&mut st.engine_bisync, "bisync (two-way sync)");
                                ui.label(
                                    egui::RichText::new("on = bisync (sync), off = copy (backup — nothing is ever deleted)")
                                        .weak()
                                        .small(),
                                );
                                ui.end_row();
                                // conflicts
                                ui.label("Conflicts");
                                let values = readonly_values(&CONFLICT_CHOICES, &st.conflict);
                                egui::ComboBox::from_id_source("conflict")
                                    .selected_text(&st.conflict)
                                    .width(220.0)
                                    .show_ui(ui, |ui| {
                                        for v in values {
                                            ui.selectable_value(&mut st.conflict, v.clone(), v);
                                        }
                                    });
                                ui.label(
                                    egui::RichText::new("which side wins when both changed: newer / older / larger / smaller")
                                        .weak()
                                        .small(),
                                );
                                ui.end_row();
                                // compare
                                ui.label("rclone compare");
                                let values = readonly_values(&COMPARE_CHOICES, &st.compare);
                                egui::ComboBox::from_id_source("compare")
                                    .selected_text(&st.compare)
                                    .width(220.0)
                                    .show_ui(ui, |ui| {
                                        for v in values {
                                            ui.selectable_value(&mut st.compare, v.clone(), v);
                                        }
                                    });
                                ui.label(
                                    egui::RichText::new("fields compared to detect changes (e.g. size,modtime)")
                                        .weak()
                                        .small(),
                                );
                                ui.end_row();
                                // debounce
                                ui.label("Save-change sync delay");
                                let mut values: Vec<String> = DEBOUNCE_CHOICES_SEC
                                    .iter()
                                    .map(|s| debounce_label(*s))
                                    .collect();
                                let cur = debounce_seconds(&st.debounce);
                                if !DEBOUNCE_CHOICES_SEC.contains(&cur) {
                                    values.insert(0, debounce_label(cur));
                                }
                                egui::ComboBox::from_id_source("debounce")
                                    .selected_text(&st.debounce)
                                    .width(220.0)
                                    .show_ui(ui, |ui| {
                                        for v in values {
                                            ui.selectable_value(&mut st.debounce, v.clone(), v);
                                        }
                                    });
                                ui.label(
                                    egui::RichText::new("push ~3 s after saves change (e.g. when you stop playing)")
                                        .weak()
                                        .small(),
                                );
                                ui.end_row();
                                // period
                                ui.label("Sync every");
                                let minutes = (cfg_interval_sec / 60).max(1);
                                let mut values: Vec<String> = SYNC_PERIODS_MIN
                                    .iter()
                                    .map(|m| period_label(*m))
                                    .collect();
                                if !SYNC_PERIODS_MIN.contains(&minutes) {
                                    values.insert(0, period_label(minutes));
                                }
                                egui::ComboBox::from_id_source("period")
                                    .selected_text(&st.period)
                                    .width(220.0)
                                    .show_ui(ui, |ui| {
                                        for v in values {
                                            ui.selectable_value(&mut st.period, v.clone(), v);
                                        }
                                    });
                                ui.label(
                                    egui::RichText::new("periodic two-way sync (pull + push)")
                                        .weak()
                                        .small(),
                                );
                                ui.end_row();
                                // game roots
                                ui.label("Game install folders");
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut st.game_roots)
                                            .desired_width(200.0),
                                    );
                                    if ui.button("📂 Browse…").clicked() {
                                        browse_root_clicked = true;
                                    }
                                });
                                ui.label(
                                    egui::RichText::new(format!(
                                        "where games are installed, e.g. {} — scanned to auto-detect game exes",
                                        crate::games::game_root_hint()
                                    ))
                                        .weak()
                                        .small(),
                                );
                                ui.end_row();
                            });
                        ui.add_space(6.0);
                        // boolean options: (label, config key, gray hint)
                        ui.checkbox(
                            &mut st.auto_sync_on_start,
                            "Start auto-sync when the app launches",
                        );
                        ui.label(
                            egui::RichText::new("runs in the background: watch + periodic sync")
                                .weak()
                                .small(),
                        );
                        ui.checkbox(&mut st.sync_on_start, "Sync on startup (pull cloud -> this PC)");
                        ui.label(egui::RichText::new("one sync when the app opens").weak().small());
                        ui.checkbox(&mut st.autostart, "Launch at startup");
                        ui.label(
                            egui::RichText::new("Windows: Startup folder / Linux: autostart / macOS: Login Items")
                                .weak()
                                .small(),
                        );
                        ui.checkbox(&mut st.minimize_to_tray, "Minimize to tray on close (Windows)");
                        ui.label(
                            egui::RichText::new("taskbar ^ icon; Exit in its menu quits for real")
                                .weak()
                                .small(),
                        );
                        ui.checkbox(&mut st.start_minimized, "Start minimized in the tray (Windows)");
                        ui.label(
                            egui::RichText::new("no window on launch — just the tray icon (requires minimize to tray)")
                                .weak()
                                .small(),
                        );
                        ui.checkbox(
                            &mut st.manifest_lookup,
                            "Use online save database (Ludusavi manifest)",
                        );
                        ui.label(
                            egui::RichText::new("MIT database of save locations; downloads ~18 MB once, then offline")
                                .weak()
                                .small(),
                        );
                        ui.checkbox(&mut st.game_watch, "Detect running games (session sync)");
                        ui.label(
                            egui::RichText::new("fetch saves when a watched game launches, push them when it exits")
                                .weak()
                                .small(),
                        );
                        ui.checkbox(&mut st.game_toast, "Show the game confirmation toast");
                        ui.label(
                            egui::RichText::new("small always-on-top window when a watched game starts/stops")
                                .weak()
                                .small(),
                        );
                        ui.checkbox(&mut st.update_check, "Check for updates at startup");
                        ui.label(
                            egui::RichText::new("one request to the GitHub releases API; asks before installing")
                                .weak()
                                .small(),
                        );
                    });
            });
        });
        // native folder pickers run outside the render closures
        if browse_local_clicked {
            if let Some(d) = pick_folder("Choose the local cloud folder") {
                st.local_path = d.to_string_lossy().to_string();
            }
        }
        if browse_root_clicked {
            if let Some(d) = pick_folder("Select a game install folder") {
                let mut roots = games::parse_game_roots(&st.game_roots);
                let ds = d.to_string_lossy().to_string();
                if !roots.iter().any(|r| r.eq_ignore_ascii_case(&ds)) {
                    roots.push(ds);
                }
                st.game_roots = roots.join("; ");
            }
        }
        if keep_editing_clicked {
            confirm = false;
        }
        if save_clicked {
            self.settings_confirm_discard = false;
            self.settings = Some(st);
            self.save_settings();
            if self.settings.is_none() {
                // saved successfully — close the settings window
                ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Close);
            }
            return;
        }
        if discard_clicked {
            self.settings = None;
            self.settings_error = None;
            self.settings_confirm_discard = false;
            ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Close);
            return;
        }
        if cancel_clicked && !confirm {
            if st.is_dirty(&cfg_snapshot) {
                // unsaved changes: show the guard banner instead of closing
                confirm = true;
            } else {
                self.settings = None;
                self.settings_error = None;
                ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Close);
                return;
            }
        }
        self.settings_confirm_discard = confirm;
        self.settings = Some(st);
    }

    fn ui_scan_dialog(&mut self, ctx: &egui::Context) {
        if self.scan_results.is_none() {
            return;
        }
        let results = self.scan_results.clone().unwrap_or_default();
        let mut checked = std::mem::take(&mut self.scan_checked);
        if checked.len() != results.len() {
            checked = vec![true; results.len()];
        }
        let mut open = true;
        let mut add_clicked = false;
        egui::Window::new("Detected save folders")
            .open(&mut open)
            .collapsible(false)
            .default_width(640.0)
            .show(ctx, |ui| {
                ui.label(format!(
                    "{} folder(s) detected — check the ones to watch:",
                    results.len()
                ));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.button("Select all").clicked() {
                        for c in checked.iter_mut() {
                            *c = true;
                        }
                    }
                    if ui.button("Select none").clicked() {
                        for c in checked.iter_mut() {
                            *c = false;
                        }
                    }
                    let n_sel = checked.iter().filter(|c| **c).count();
                    ui.label(egui::RichText::new(format!("{n_sel} selected")).weak());
                });
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .max_height(320.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (i, (_, p)) in results.iter().enumerate() {
                            ui.checkbox(&mut checked[i], p.to_string_lossy());
                        }
                    });
                ui.add_space(6.0);
                if ui.button("Add selected").clicked() {
                    add_clicked = true;
                }
            });
        self.scan_checked = checked;
        if add_clicked {
            self.add_scanned();
            return;
        }
        if !open {
            self.scan_results = None;
            self.scan_checked = Vec::new();
        }
    }

    fn ui_remove_dialog(&mut self, ctx: &egui::Context) {
        if self.remove_dlg.is_none() {
            return;
        }
        let dlg = self.remove_dlg.clone().unwrap_or_default();
        let mut ignore = self.remove_ignore;
        let mut open = true;
        let mut remove_clicked = false;
        let mut cancel_clicked = false;
        egui::Window::new("Remove folder")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(egui::RichText::new(format!("Stop watching [{}] ?", dlg.0)).strong());
                ui.label(egui::RichText::new(&dlg.1).weak());
                ui.label("Files already in the cloud are kept.");
                ui.add_space(4.0);
                ui.checkbox(
                    &mut ignore,
                    "Don't suggest this folder again in future scans",
                );
                ui.label(
                    egui::RichText::new(
                        "(recommended for online games with native cloud saves and false positives)",
                    )
                    .weak()
                    .small(),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Remove").clicked() {
                        remove_clicked = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel_clicked = true;
                    }
                });
            });
        self.remove_ignore = ignore;
        if remove_clicked {
            self.confirm_remove();
            return;
        }
        if cancel_clicked || !open {
            self.remove_dlg = None;
        }
    }

    fn ui_rename_dialog(&mut self, ctx: &egui::Context) {
        if self.rename_dlg.is_none() {
            return;
        }
        let (old_key, mut buf) = self.rename_dlg.clone().unwrap_or_default();
        let mut open = true;
        let mut rename_clicked = false;
        let mut cancel_clicked = false;
        egui::Window::new("Rename key")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(format!(
                    "New name for [{old_key}] (max {} chars):",
                    crate::folders::MAX_KEY_LEN
                ));
                ui.label(
                    egui::RichText::new("The cloud folder is moved too; a resync will follow.")
                        .weak()
                        .small(),
                );
                let resp =
                    ui.add(egui::TextEdit::singleline(&mut buf).desired_width(280.0));
                // Enter confirms, like the Rename button
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    rename_clicked = true;
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Rename").clicked() {
                        rename_clicked = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel_clicked = true;
                    }
                });
            });
        self.rename_dlg = Some((old_key, buf));
        if rename_clicked {
            self.confirm_rename();
            return;
        }
        if cancel_clicked || !open {
            self.rename_dlg = None;
        }
    }

    fn ui_game_exe_dialog(&mut self, ctx: &egui::Context) {
        if self.game_exe_dlg.is_none() {
            return;
        }
        let Some(mut dlg) = self.game_exe_dlg.take() else {
            return;
        };
        let folders: Vec<FolderEntry> = self.cfg.folders.clone();
        let mut open = true;
        let mut save_clicked = false;
        let mut clear_clicked = false;
        egui::Window::new("Game executables (detection)")
            .open(&mut open)
            .collapsible(false)
            .default_width(780.0)
            .default_height(340.0)
            .show(ctx, |ui| {
                ui.label(
                    "Watched folders — set the game's .exe to guarantee detection (leave empty for auto-detection only):",
                );
                egui::ScrollArea::vertical()
                    .max_height(180.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        egui::Grid::new("gamexe_grid")
                            .striped(true)
                            .num_columns(3)
                            .show(ui, |ui| {
                                ui.strong("key");
                                ui.strong("path");
                                ui.strong("game_exe");
                                ui.end_row();
                                for f in folders.iter().filter(|f| !f.path.is_empty()) {
                                    let sel = dlg.selected.as_deref() == Some(f.key.as_str());
                                    let exes = f
                                        .game_exe
                                        .as_ref()
                                        .map(|e| e.list().join(", "))
                                        .unwrap_or_default();
                                    if ui.selectable_label(sel, &f.key).clicked()
                                        || ui.selectable_label(sel, &f.path).clicked()
                                        || ui.selectable_label(sel, &exes).clicked()
                                    {
                                        dlg.selected = Some(f.key.clone());
                                        dlg.exe_buffer = exes.clone();
                                    }
                                    ui.end_row();
                                }
                            });
                    });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Game exe(s), comma-separated:");
                    ui.add(
                        egui::TextEdit::singleline(&mut dlg.exe_buffer).desired_width(280.0),
                    );
                    if ui.button("Save").clicked() {
                        save_clicked = true;
                    }
                    if ui.button("Clear").clicked() {
                        clear_clicked = true;
                    }
                });
                ui.label(
                    egui::RichText::new(
                        "Examples: terraria.exe, stardew valley.exe — auto-detection also scans your game roots (Settings) and Steam installs; CLI: games / game-root",
                    )
                    .weak()
                    .small(),
                );
            });
        self.game_exe_dlg = Some(dlg);
        if save_clicked {
            self.game_exe_save(false);
            return;
        }
        if clear_clicked {
            self.game_exe_save(true);
            return;
        }
        if !open {
            self.game_exe_dlg = None;
        }
    }

    /// Proposal shown when a game launch was auto-detected for a folder
    /// with no manual executable: one click saves the detected exe.
    /// The suggestion is persisted in the config (FolderEntry.extra), so
    /// it reappears next time Nuage starts until used or ignored.
    fn ui_exe_suggestion(&mut self, ctx: &egui::Context) {
        if self.exe_suggest_snoozed {
            return;
        }
        let Some((key, exe)) = self.pending_exe_suggestion() else {
            return;
        };
        let path = self
            .cfg
            .folders
            .iter()
            .find(|f| f.key == key)
            .map(|f| f.path.clone())
            .unwrap_or_default();
        let mut open = true;
        let mut use_clicked = false;
        let mut ignore_clicked = false;
        egui::Window::new("Executable detected")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(egui::RichText::new("Nuage detected a game executable:").strong());
                ui.add_space(4.0);
                ui.label(egui::RichText::new(&exe).monospace().size(14.0));
                ui.label(format!("for [{key}]"));
                ui.label(egui::RichText::new(&path).weak().small());
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(
                        "Save it as this folder's game executable? Auto-detection already \
                         works — saving makes it explicit and guaranteed (game binary: \
                         .exe on Windows, .app on macOS, any binary on Linux).",
                    )
                    .weak()
                    .small(),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(format!("Use \"{exe}\"")).clicked() {
                        use_clicked = true;
                    }
                    if ui.button("Ignore").clicked() {
                        ignore_clicked = true;
                    }
                });
            });
        if use_clicked {
            self.exe_suggestion_use(&key, &exe);
        } else if ignore_clicked {
            self.exe_suggestion_ignore(&key, &exe);
        } else if !open {
            // × = snooze for this session; the suggestion stays persisted
            // and is proposed again the next time Nuage starts.
            self.exe_suggest_snoozed = true;
        }
    }

    fn ui_about(&mut self, ctx: &egui::Context) {
        if !self.show_about {
            return;
        }
        let mut open = true;
        let mut ok_clicked = false;
        egui::Window::new("About Nuage")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(10.0);
                    ui.add(
                        egui::Image::new(egui::include_image!(
                            "../../packaging/icons/logo-complete-small.png"
                        ))
                        .max_size(egui::vec2(300.0, 120.0)),
                    );
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new("Nuage — Cloud Save Sync").strong().size(16.0));
                    ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(
                            "Bidirectional sync of your PC game saves to your own cloud\n(OneDrive, Google Drive, Dropbox…) via rclone bisync.\nNo account on our side — your saves never leave your cloud.",
                        )
                        .weak(),
                    );
                    ui.add_space(6.0);
                    ui.label("Free & open source — MIT License");
                    ui.hyperlink("https://github.com/benjamin-bock/nuage");
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.small_button("Open log file").clicked() {
                            if let Err(e) = crate::util::open_path(&crate::log::log_path()) {
                                self.error_popup =
                                    Some(format!("Could not open the log file: {e}"));
                            }
                        }
                        if ui.small_button("Open config folder").clicked() {
                            if let Err(e) = crate::util::open_path(&crate::config::config_dir()) {
                                self.error_popup =
                                    Some(format!("Could not open the config folder: {e}"));
                            }
                        }
                    });
                    ui.add_space(8.0);
                    if ui.button("OK").clicked() {
                        ok_clicked = true;
                    }
                });
            });
        if ok_clicked || !open {
            self.show_about = false;
        }
    }

    fn ui_update_dialogs(&mut self, ctx: &egui::Context) {
        // update available (packaged builds)
        if let Some(info) = self.update_info.clone() {
            let mut open = true;
            let mut install_clicked = false;
            let mut skip_clicked = false;
            let mut later_clicked = false;
            egui::Window::new("Update available")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(
                        egui::RichText::new(format!("🎉 Nuage {} is available", info.tag))
                            .strong()
                            .size(15.0),
                    );
                    ui.label(
                        egui::RichText::new(format!(
                            "Installed version: {}",
                            env!("CARGO_PKG_VERSION")
                        ))
                        .weak(),
                    );
                    let notes = info.notes.trim();
                    if !notes.is_empty() {
                        egui::ScrollArea::vertical()
                            .max_height(200.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(&notes[..notes.len().min(4000)]).wrap(),
                                );
                            });
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("⬇ Install and restart").clicked() {
                            install_clicked = true;
                        }
                        if ui.button("Skip this version").clicked() {
                            skip_clicked = true;
                        }
                        if ui.button("Later").clicked() {
                            later_clicked = true;
                        }
                    });
                });
            if install_clicked {
                self.update_info = None;
                self.download_update(info);
                return;
            }
            if skip_clicked {
                self.skip_update(&info);
                self.update_info = None;
                return;
            }
            if later_clicked || !open {
                self.update_info = None;
            }
        }
        // update available but no self-update (debug builds)
        if let Some(info) = self.update_url_prompt.clone() {
            let mut open = true;
            let mut open_clicked = false;
            let mut cancel_clicked = false;
            egui::Window::new("Nuage — update available")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(format!(
                        "Nuage {} is available (installed: {}).",
                        info.tag,
                        env!("CARGO_PKG_VERSION")
                    ));
                    ui.label("Open the releases page to download it?");
                    ui.label(
                        egui::RichText::new("(Automatic install works in the packaged app only.)")
                            .weak()
                            .small(),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("Open releases page").clicked() {
                            open_clicked = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel_clicked = true;
                        }
                    });
                });
            if open_clicked {
                open_url(&info.url);
                self.update_url_prompt = None;
                return;
            }
            if cancel_clicked || !open {
                self.update_url_prompt = None;
            }
        }
        // update downloaded: confirm restart
        if let Some((_, info)) = self.update_ready.clone() {
            let mut open = true;
            let mut restart_clicked = false;
            let mut cancel_clicked = false;
            egui::Window::new("Nuage — update ready")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(format!("Nuage {} has been downloaded.", info.tag));
                    ui.label("Restart now to install it? Nuage closes and reopens automatically (verified restart, up to ~1 minute).");
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("Restart now").clicked() {
                            restart_clicked = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel_clicked = true;
                        }
                    });
                });
            if restart_clicked {
                self.confirm_restart();
                return;
            }
            if cancel_clicked {
                self.push_log(
                    "Update canceled — you will be prompted again at the next start.",
                    LogTag::Normal,
                );
                self.update_ready = None;
                return;
            }
            if !open {
                self.update_ready = None;
            }
        }
    }

    fn ui_conflicts_dialog(&mut self, ctx: &egui::Context) {
        if self.conflicts.is_none() {
            return;
        }
        let divs = self.conflicts.clone().unwrap_or_default();
        let mut conflict_key = self.conflict_key.clone();
        let mut open = true;
        let mut keep_local = false;
        let mut keep_cloud = false;
        let mut cancel_clicked = false;
        egui::Window::new("⚠ Save conflicts detected")
            .open(&mut open)
            .collapsible(false)
            .default_width(720.0)
            .default_height(480.0)
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new(
                        "Both sides changed independently. Pick which version to keep:",
                    )
                    .strong(),
                );
                let mut keys: Vec<String> = self
                    .cfg
                    .folders
                    .iter()
                    .filter(|f| divs.contains_key(&f.key))
                    .map(|f| f.key.clone())
                    .collect();
                keys.sort();
                if keys.len() > 1 {
                    ui.horizontal(|ui| {
                        ui.label("Folder:");
                        egui::ComboBox::from_id_source("conflict_key")
                            .selected_text(&conflict_key)
                            .width(240.0)
                            .show_ui(ui, |ui| {
                                for k in &keys {
                                    ui.selectable_value(&mut conflict_key, k.clone(), k);
                                }
                            });
                    });
                }
                let Some(d) = divs.get(&conflict_key).cloned() else {
                    return;
                };
                ui.add_space(4.0);
                ui.columns(2, |cols| {
                    for i in 0..2 {
                        let (side, other, is_local) = if i == 0 {
                            (&d.local, &d.remote, true)
                        } else {
                            (&d.remote, &d.local, false)
                        };
                        cols[i].group(|ui| {
                            let title = if is_local {
                                format!("💻 This PC (local) — {conflict_key}")
                            } else {
                                format!("☁ Cloud — {conflict_key}")
                            };
                            ui.label(egui::RichText::new(title).strong());
                            ui.separator();
                            let label = if is_local { "cloud" } else { "local" };
                            ui.label(
                                egui::RichText::new(format!(
                                    "Last modified: {}",
                                    fmt_mtime(side.latest_mtime)
                                ))
                                .strong(),
                            );
                            if side.latest_mtime > 0.0 && other.latest_mtime > 0.0 {
                                let diff = (side.latest_mtime - other.latest_mtime).abs();
                                if side.latest_mtime > other.latest_mtime {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "  → newer than {label} by {}",
                                            fmt_duration(diff)
                                        ))
                                        .color(egui::Color32::from_rgb(0x22, 0x88, 0x33)),
                                    );
                                } else if side.latest_mtime < other.latest_mtime {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "  → older than {label} by {}",
                                            fmt_duration(diff)
                                        ))
                                        .color(egui::Color32::from_rgb(0xcc, 0x88, 0x00)),
                                    );
                                }
                            }
                            ui.label(format!(
                                "Files: {}  ({})",
                                side.file_count,
                                fmt_size(side.total_size)
                            ));
                            ui.add_space(4.0);
                            egui::ScrollArea::vertical()
                                .max_height(220.0)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    for f in side.files.iter().take(50) {
                                        ui.label(
                                            egui::RichText::new(format!("  {f}"))
                                                .monospace()
                                                .small(),
                                        );
                                    }
                                    if side.files.len() > 50 {
                                        ui.label(format!(
                                            "  … and {} more",
                                            side.files.len() - 50
                                        ));
                                    }
                                });
                        });
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("💻 Keep local").clicked() {
                        keep_local = true;
                    }
                    if ui.button("☁ Keep cloud").clicked() {
                        keep_cloud = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel_clicked = true;
                    }
                });
            });
        self.conflict_key = conflict_key;
        if keep_local {
            let key = self.conflict_key.clone();
            self.resolve_conflict(key, "local".to_string());
            return;
        }
        if keep_cloud {
            let key = self.conflict_key.clone();
            self.resolve_conflict(key, "remote".to_string());
            return;
        }
        if cancel_clicked || !open {
            self.conflicts = None;
        }
    }

    fn ui_error_popup(&mut self, ctx: &egui::Context) {
        if self.error_popup.is_none() {
            return;
        }
        let err = self.error_popup.clone().unwrap_or_default();
        let mut open = true;
        let mut ok_clicked = false;
        egui::Window::new("Nuage")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(egui::RichText::new(err).color(egui::Color32::from_rgb(0xcc, 0x33, 0x33)));
                ui.add_space(6.0);
                if ui.button("OK").clicked() {
                    ok_clicked = true;
                }
            });
        if ok_clicked || !open {
            self.error_popup = None;
        }
    }

    // -------------------------------------------------- UI: toast ----

    pub(crate) fn ui_toast(&mut self, ctx: &egui::Context) {
        let Some(t) = self.toast.clone() else {
            return;
        };
        let id = toast_viewport_id();
        const W: f32 = 380.0;
        const H: f32 = 96.0;
        let monitor = ctx.input(|i| i.viewport().monitor_size);
        let mut builder = egui::ViewportBuilder::default()
            .with_title("Nuage")
            .with_decorations(false)
            .with_resizable(false)
            .with_always_on_top()
            .with_inner_size([W, H]);
        if let Some(m) = monitor {
            builder = builder.with_position(egui::pos2((m.x - W - 24.0).max(0.0), 40.0));
        }
        let accent = t.kind.color();
        let text_color = egui::Color32::from_rgb(0xcd, 0xd6, 0xf4);
        let clicked = ctx.show_viewport_immediate(id, builder, |ctx, _class| {
            // Opaque card filling the whole window: eframe 0.28 cannot do
            // per-viewport transparency reliably (the GL config is shared
            // with the main window and the clear color is global), so the
            // card IS the window — dark background, full-height severity
            // accent bar on the left edge, Nuage logo, title + message,
            // vertically centered. No emoji anywhere (bundled fonts can
            // render them as tofu boxes — the reported "artifacts").
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(0x1e, 0x1e, 0x2e))
                        .inner_margin(egui::Margin::same(0.0)),
                )
                .show(ctx, |ui| {
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        // full-height accent bar on the left edge
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(4.0, ui.available_height()),
                            egui::Sense::hover(),
                        );
                        ui.painter()
                            .rect_filled(rect, egui::Rounding::same(0.0), accent);
                        ui.add_space(12.0);
                        // Nuage logo (image loaders are installed in run())
                        ui.add(
                            egui::Image::new(egui::include_image!(
                                "../../packaging/icons/app-64.png"
                            ))
                            .fit_to_exact_size(egui::vec2(40.0, 40.0)),
                        );
                        ui.add_space(10.0);
                        let text_w = W - 4.0 - 12.0 - 40.0 - 10.0 - 14.0;
                        ui.allocate_ui_with_layout(
                            egui::vec2(text_w, 60.0),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                ui.label(
                                    egui::RichText::new(&t.title)
                                        .strong()
                                        .size(14.0)
                                        .color(text_color),
                                );
                                ui.add_space(3.0);
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&t.text)
                                            .size(12.0)
                                            .color(accent),
                                    )
                                    .wrap(),
                                );
                            },
                        );
                        ui.add_space(14.0);
                    });
                })
                .response
                .clicked()
        });
        if clicked {
            ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Close);
            self.toast = None;
        }
    }
}
