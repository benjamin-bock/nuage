//! egui GUI — port of savesync/gui.py (main window, actions, lifecycle)
//! and savesync/tray.py (Windows system-tray icon). The dialog rendering
//! lives in gui_dialogs.rs (same crate, `impl GuiApp`).
//!
//! Layout mirrors the Tkinter app: menu bar (File / Edit / Tools / Help),
//! a 3-button quick toolbar (🔄 Sync now / ▶ Auto-sync / ⏹ Stop), the
//! watched-folders table with a right-click context menu, the log pane
//! and the status bar.
//!
//! Long operations (scan, sync, rename…) run on worker threads and talk
//! back through a channel, like the Python app's msgq/uibq + `after()`
//! polling — the UI stays responsive and only touches egui on the main
//! thread. The Watcher / GameWatcher / session hooks are the same core
//! objects the CLI uses; game-session toasts are an always-on-top egui
//! viewport (top-right, auto-dismiss ~6 s, click to dismiss).
//!
//! Tray (Windows only, like tray.available() in Python): right-click menu
//! Show / Sync now / Scan for saves… / Auto-sync / Exit; closing the
//! window minimizes to the tray when `minimize_to_tray` is on.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use serde_json::Value;

use crate::config::{self, Config, FolderEntry};
use crate::divergence::{self, Divergence};
use crate::folders;
use crate::games::{self, GameState};
use crate::log as applog;
use crate::sync::{self, SyncResult};
use crate::updater::{self, UpdateInfo};
use crate::util;
use crate::watcher::{self, Watcher};
use crate::{autostart, detect};

// ---------------------------------------------------- pure helpers ----
// (ported from gui.py; unit-tested at the bottom)

pub const SYNC_PERIODS_MIN: [u64; 7] = [1, 5, 10, 15, 30, 60, 180];
pub const RECOMMENDED_PERIOD_MIN: u64 = 5;
pub const PROVIDER_CHOICES: [&str; 6] =
    ["onedrive-local", "onedrive", "gdrive", "dropbox", "icloud", "local"];
pub const CONFLICT_CHOICES: [&str; 4] = ["newer", "older", "larger", "smaller"];
pub const COMPARE_CHOICES: [&str; 5] =
    ["size,modtime", "size", "modtime", "checksum", "size,modtime,checksum"];
pub const DEBOUNCE_CHOICES_SEC: [u64; 6] = [1, 2, 3, 5, 10, 30];
pub const RECOMMENDED_DEBOUNCE_SEC: u64 = 3;

pub fn period_label(minutes: u64) -> String {
    let mut base = match minutes {
        1 => "1 minute".to_string(),
        60 => "1 hour".to_string(),
        180 => "3 hours".to_string(),
        n => format!("{n} minutes"),
    };
    if minutes == RECOMMENDED_PERIOD_MIN {
        base.push_str("  (recommended)");
    }
    base
}

pub fn period_minutes(label: &str) -> u64 {
    let digits: String = label
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let Ok(mut n) = digits.parse::<u64>() else {
        return RECOMMENDED_PERIOD_MIN;
    };
    if n == 0 {
        return RECOMMENDED_PERIOD_MIN;
    }
    if label.contains("hour") {
        n *= 60;
    }
    n
}

pub fn debounce_label(seconds: u64) -> String {
    let mut base = format!("{seconds} s");
    if seconds == RECOMMENDED_DEBOUNCE_SEC {
        base.push_str("  (recommended)");
    }
    base
}

pub fn debounce_seconds(label: &str) -> u64 {
    let digits: String = label
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits
        .parse::<u64>()
        .unwrap_or(RECOMMENDED_DEBOUNCE_SEC)
}

/// Config 'remote' -> (provider choice, local path).
pub fn split_remote(remote: &str) -> (String, String) {
    let remote = remote.trim();
    if let Some(rest) = remote.strip_prefix("local:") {
        return ("local".to_string(), rest.trim().to_string());
    }
    (remote.to_string(), String::new())
}

/// (provider choice, local path) -> config 'remote'.
pub fn join_remote(provider: &str, local_path: &str) -> String {
    let provider = provider.trim();
    if provider == "local" {
        return format!("local:{}", local_path.trim());
    }
    provider.to_string()
}

/// Drop-down values: the predefined choices, plus the current value when
/// it is a custom one, so an existing config stays displayable.
pub fn readonly_values(choices: &[&str], current: &str) -> Vec<String> {
    let mut values: Vec<String> = choices.iter().map(|s| s.to_string()).collect();
    if !current.is_empty() && !values.iter().any(|v| v == current) {
        values.insert(0, current.to_string());
    }
    values
}

pub(crate) fn now_string() -> String {
    chrono::Local::now()
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

pub(crate) fn pick_folder(title: &str) -> Option<PathBuf> {
    rfd::FileDialog::new().set_title(title).pick_folder()
}

/// File picker for a game executable. Filters are platform-appropriate:
/// .exe on Windows, .app bundles on macOS, anything on Linux.
pub(crate) fn pick_exe_file(title: &str) -> Option<PathBuf> {
    let d = rfd::FileDialog::new().set_title(title);
    #[cfg(windows)]
    let d = d.add_filter("Executable", &["exe"]);
    #[cfg(target_os = "macos")]
    let d = d.add_filter("Application", &["app"]);
    d.pick_file()
}

pub(crate) fn open_url(url: &str) {
    #[cfg(windows)]
    {
        let _ = util::run_capture("cmd", &["/c", "start", "", url], 10);
    }
    #[cfg(target_os = "macos")]
    {
        let _ = util::run_capture("open", &[url], 10);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = util::run_capture("xdg-open", &[url], 10);
    }
}

// ---------------------------------------------------- UI messages ----

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LogTag {
    Normal,
    Error,
    Warn,
    Ok,
}

impl LogTag {
    pub(crate) fn color(self) -> egui::Color32 {
        match self {
            LogTag::Normal => egui::Color32::PLACEHOLDER,
            LogTag::Error => egui::Color32::from_rgb(0xcc, 0x33, 0x33),
            LogTag::Warn => egui::Color32::from_rgb(0xcc, 0x88, 0x00),
            LogTag::Ok => egui::Color32::from_rgb(0x22, 0x88, 0x33),
        }
    }
}

/// Messages worker threads send to the UI thread (the Python app's
/// msgq/uibq equivalent).
pub(crate) enum UiMsg {
    Log(String, LogTag),
    Toast(String, String, String), // stage, game, key
    UpdateAvailable(UpdateInfo),
    UpdateReady(PathBuf, UpdateInfo),
    ScanResults(Vec<(PathBuf, PathBuf)>),
    Conflicts(HashMap<String, Divergence>),
    GameExeDetected(String, String), // key, exe — auto-detected launch, no manual exe
    GameMap(
        HashMap<String, (String, games::ExeSrc)>,
        HashMap<String, String>,
    ), // key -> (display text, source), norm exe -> full path
    Refresh,
}

pub(crate) fn worker_log(tx: &Sender<UiMsg>) -> impl Fn(&str) + Send + Sync + 'static {
    let tx = tx.clone();
    move |m: &str| {
        let _ = tx.send(UiMsg::Log(m.to_string(), LogTag::Normal));
    }
}

// ---------------------------------------------------- dialog state ----

/// Toast severity — drives the accent color (Catppuccin Mocha palette,
/// same as the rest of the GUI).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToastKind {
    Info,
    Ok,
    Err,
}

impl ToastKind {
    pub(crate) fn color(self) -> egui::Color32 {
        match self {
            ToastKind::Info => egui::Color32::from_rgb(0x89, 0xdc, 0xeb),
            ToastKind::Ok => egui::Color32::from_rgb(0xa6, 0xe3, 0xa1),
            ToastKind::Err => egui::Color32::from_rgb(0xf3, 0x8b, 0xa8),
        }
    }
}

#[derive(Clone)]
pub(crate) struct ToastState {
    pub title: String,
    pub text: String,
    pub kind: ToastKind,
    pub shown_at: Instant,
}

pub(crate) fn toast_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("nuage_toast")
}

pub(crate) fn settings_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("nuage_settings")
}

/// Settings dialog state (port of SettingsDialog's tk variables).
#[derive(PartialEq)]
pub(crate) struct SettingsState {
    pub provider: String,
    pub local_path: String,
    pub remote_dir: String,
    pub engine_bisync: bool,
    pub conflict: String,
    pub compare: String,
    pub debounce: String,
    pub period: String,
    pub game_roots: String,
    pub auto_sync_on_start: bool,
    pub sync_on_start: bool,
    pub autostart: bool,
    pub minimize_to_tray: bool,
    pub start_minimized: bool,
    pub manifest_lookup: bool,
    pub game_watch: bool,
    pub game_toast: bool,
    pub update_check: bool,
}

impl SettingsState {
    pub(crate) fn from_cfg(cfg: &Config) -> Self {
        let (provider, local_path) = split_remote(&cfg.remote);
        let minutes = (cfg.interval_sec / 60).max(1);
        SettingsState {
            provider,
            local_path,
            remote_dir: cfg.remote_dir.clone(),
            engine_bisync: cfg.engine != "copy",
            conflict: cfg.conflict_resolve.clone(),
            compare: cfg.compare.clone(),
            debounce: debounce_label(cfg.watch_debounce_sec),
            period: period_label(minutes),
            game_roots: cfg.game_roots.join("; "),
            auto_sync_on_start: cfg.auto_sync_on_start,
            sync_on_start: cfg.sync_on_start,
            autostart: cfg.autostart,
            minimize_to_tray: cfg.minimize_to_tray,
            start_minimized: cfg.start_minimized,
            manifest_lookup: cfg.manifest_lookup,
            game_watch: cfg.game_watch,
            game_toast: cfg.game_toast,
            update_check: cfg.update_check,
        }
    }

    /// True when the edited values differ from the saved config — used by
    /// the unsaved-changes guard when the settings window is closed.
    pub(crate) fn is_dirty(&self, cfg: &Config) -> bool {
        *self != Self::from_cfg(cfg)
    }
}

#[cfg(windows)]
pub(crate) struct TrayState {
    pub icon: tray_icon::TrayIcon,
    pub show_item: tray_icon::menu::MenuItem,
    pub sync_item: tray_icon::menu::MenuItem,
    pub scan_item: tray_icon::menu::MenuItem,
    pub auto_item: tray_icon::menu::CheckMenuItem,
    pub exit_item: tray_icon::menu::MenuItem,
}

#[cfg(windows)]
fn build_tray(tooltip: &str, auto_on: bool) -> Result<TrayState, String> {
    use tray_icon::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
    let menu = Menu::new();
    let show_item = MenuItem::new("Show Nuage", true, None);
    let sync_item = MenuItem::new("Sync now", true, None);
    let scan_item = MenuItem::new("Scan for saves...", true, None);
    let auto_item = CheckMenuItem::new("Auto-sync", true, auto_on, None);
    let exit_item = MenuItem::new("Exit", true, None);
    menu.append(&show_item).map_err(|e| e.to_string())?;
    menu.append(&sync_item).map_err(|e| e.to_string())?;
    menu.append(&scan_item).map_err(|e| e.to_string())?;
    menu.append(&auto_item).map_err(|e| e.to_string())?;
    menu.append(&PredefinedMenuItem::separator())
        .map_err(|e| e.to_string())?;
    menu.append(&exit_item).map_err(|e| e.to_string())?;

    let icon_data =
        eframe::icon_data::from_png_bytes(include_bytes!("../../packaging/icons/app-256.png"))
            .map_err(|e| e.to_string())?;
    let icon = tray_icon::Icon::from_rgba(icon_data.rgba, icon_data.width, icon_data.height)
        .map_err(|e| e.to_string())?;
    let tray = tray_icon::TrayIconBuilder::new()
        .with_tooltip(tooltip)
        .with_menu(Box::new(menu))
        .with_icon(icon)
        .build()
        .map_err(|e| e.to_string())?;
    Ok(TrayState {
        icon: tray,
        show_item,
        sync_item,
        scan_item,
        auto_item,
        exit_item,
    })
}

// ---------------------------------------------------- the app ----

pub(crate) struct GuiApp {
    pub cfg: Config,
    pub rx: Receiver<UiMsg>,
    pub tx: Sender<UiMsg>,
    pub log_lines: Vec<(String, LogTag)>,
    pub selected: Option<String>,
    pub worker_running: Arc<AtomicBool>,
    pub watcher: Option<Arc<Watcher>>,
    pub game_state: Arc<GameState>,
    pub game_watcher: Option<games::GameWatcher>,
    pub toast: Option<ToastState>,
    // dialogs
    pub settings: Option<SettingsState>,
    pub settings_error: Option<String>,
    pub settings_confirm_discard: bool,
    pub scan_results: Option<Vec<(PathBuf, PathBuf)>>,
    pub scan_checked: Vec<bool>,
    pub remove_dlg: Option<(String, String)>,
    pub remove_ignore: bool,
    pub rename_dlg: Option<(String, String)>,
    pub show_about: bool,
    pub update_info: Option<UpdateInfo>,
    pub update_url_prompt: Option<UpdateInfo>,
    pub update_ready: Option<(PathBuf, UpdateInfo)>,
    pub conflicts: Option<HashMap<String, Divergence>>,
    pub conflict_key: String,
    pub error_popup: Option<String>,
    // Executable path column + detected-exe proposal
    pub exe_map: HashMap<String, (String, games::ExeSrc)>,
    pub exe_norm2path: HashMap<String, String>,
    pub exe_map_at: Option<Instant>,
    pub exe_map_running: bool,
    pub exe_suggest_snoozed: bool,
    // lifecycle
    pub started: Instant,
    pub done_sync_start: bool,
    pub done_watch_start: bool,
    pub done_game_watch: bool,
    pub done_update_check: bool,
    pub done_quota: bool,
    pub tray_checked: bool,
    pub quitting: bool,
    pub pending_quit_at: Option<Instant>,
    /// dev/testing hook state (NUAGE_DEV_SETTINGS env var)
    pub dev_settings_opened: bool,
    #[cfg(windows)]
    pub tray: Option<TrayState>,
}

impl GuiApp {
    pub(crate) fn new(cfg: Config) -> Self {
        let (tx, rx) = channel();
        GuiApp {
            cfg,
            rx,
            tx,
            log_lines: Vec::new(),
            selected: None,
            worker_running: Arc::new(AtomicBool::new(false)),
            watcher: None,
            game_state: Arc::new(GameState::new()),
            game_watcher: None,
            toast: None,
            settings: None,
            settings_error: None,
            settings_confirm_discard: false,
            scan_results: None,
            scan_checked: Vec::new(),
            remove_dlg: None,
            remove_ignore: true,
            rename_dlg: None,
            show_about: false,
            update_info: None,
            update_url_prompt: None,
            update_ready: None,
            conflicts: None,
            conflict_key: String::new(),
            error_popup: None,
            exe_map: HashMap::new(),
            exe_norm2path: HashMap::new(),
            exe_map_at: None,
            exe_map_running: false,
            exe_suggest_snoozed: false,
            started: Instant::now(),
            done_sync_start: false,
            done_watch_start: false,
            done_game_watch: false,
            done_update_check: false,
            done_quota: false,
            tray_checked: false,
            quitting: false,
            pending_quit_at: None,
            dev_settings_opened: false,
            #[cfg(windows)]
            tray: None,
        }
    }

    pub(crate) fn watching(&self) -> bool {
        self.watcher.is_some()
    }

    pub(crate) fn push_log(&mut self, msg: &str, tag: LogTag) {
        applog::app_log(msg);
        self.log_lines.push((msg.to_string(), tag));
        if self.log_lines.len() > 5000 {
            self.log_lines.drain(0..1000);
        }
    }

    /// Run a long operation on a worker thread (the Python app's
    /// _run_bg). Only one at a time; `refresh` reloads the config when
    /// the operation finishes.
    pub(crate) fn run_bg(&mut self, refresh: bool, f: impl FnOnce(Sender<UiMsg>) + Send + 'static) {
        if self.worker_running.swap(true, Ordering::SeqCst) {
            self.push_log("An operation is already running.", LogTag::Warn);
            return;
        }
        let tx = self.tx.clone();
        let flag = self.worker_running.clone();
        std::thread::spawn(move || {
            f(tx.clone());
            flag.store(false, Ordering::SeqCst);
            if refresh {
                let _ = tx.send(UiMsg::Refresh);
            }
        });
    }

    pub(crate) fn no_dialog_open(&self) -> bool {
        self.settings.is_none()
            && self.scan_results.is_none()
            && self.remove_dlg.is_none()
            && self.rename_dlg.is_none()
            && !self.show_about
            && self.update_info.is_none()
            && self.update_url_prompt.is_none()
            && self.update_ready.is_none()
            && self.conflicts.is_none()
            && self.error_popup.is_none()
            && (self.exe_suggest_snoozed || self.pending_exe_suggestion().is_none())
    }

    // -------------------------------------------------- update loop ----

    fn drain_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                UiMsg::Log(m, tag) => self.push_log(&m, tag),
                UiMsg::Toast(stage, game, key) => {
                    if self.cfg.game_toast {
                        self.show_toast(&stage, &game, &key);
                    }
                }
                UiMsg::UpdateAvailable(info) => self.on_update_available(info, ctx),
                UiMsg::UpdateReady(path, info) => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    self.update_ready = Some((path, info));
                }
                UiMsg::ScanResults(found) => self.on_scan_results(found),
                UiMsg::Conflicts(divs) => self.on_conflicts(divs),
                UiMsg::GameExeDetected(key, exe) => self.on_game_exe_detected(&key, &exe),
                UiMsg::GameMap(map, norm2path) => {
                    self.exe_map = map;
                    self.exe_norm2path = norm2path;
                    self.exe_map_at = Some(Instant::now());
                    self.exe_map_running = false;
                }
                UiMsg::Refresh => {
                    self.cfg = config::load_config();
                    self.update_tray_tooltip();
                }
            }
        }
    }

    fn run_startup_tasks(&mut self) {
        let el = self.started.elapsed();
        if !self.done_quota && el >= Duration::from_millis(1500) {
            self.done_quota = true;
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let cfg = config::load_config();
                let log = |_: &str| {};
                let env = sync::real_sync_env(&log);
                let _ = sync::check_quota(&cfg, &env, 300);
                let _ = tx.send(UiMsg::Refresh);
            });
        }
        if !self.done_sync_start && el >= Duration::from_millis(600) {
            self.done_sync_start = true;
            if self.cfg.sync_on_start {
                self.do_sync();
            }
        }
        if !self.done_watch_start && el >= Duration::from_millis(1200) {
            self.done_watch_start = true;
            if self.cfg.auto_sync_on_start {
                self.do_start_watch();
            }
        }
        if !self.done_game_watch && el >= Duration::from_millis(1500) {
            self.done_game_watch = true;
            if self.cfg.game_watch {
                self.start_game_watch();
            }
        }
        if !self.done_update_check && el >= Duration::from_millis(2500) {
            self.done_update_check = true;
            if self.cfg.update_check {
                self.check_updates_bg();
            }
        }
        if !self.tray_checked {
            self.tray_checked = true;
            #[cfg(windows)]
            if self.cfg.minimize_to_tray {
                self.init_tray();
            }
        }
        if let Some(at) = self.pending_quit_at {
            if Instant::now() >= at {
                self.pending_quit_at = None;
                self.quitting = true;
            }
        }
        // Refresh the auto-detected executable map for the table's
        // Executable column (~every 10 s; the root scan itself is cached
        // 300 s globally, so this stays cheap).
        let map_due = self
            .exe_map_at
            .map(|t| t.elapsed() >= Duration::from_secs(10))
            .unwrap_or(true);
        if map_due && !self.exe_map_running && !self.cfg.folders.is_empty() {
            self.exe_map_running = true;
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let cfg = config::load_config();
                let (map, norm2path) = games::game_map_and_paths_real(&cfg);
                let disp = games::build_exe_display_map(&cfg, &map, &norm2path);
                let _ = tx.send(UiMsg::GameMap(disp, norm2path));
            });
        }
    }

    fn handle_close(&mut self, ctx: &egui::Context) {
        if self.quitting || !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        #[cfg(windows)]
        {
            if self.tray.is_some() && self.cfg.minimize_to_tray {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.push_log(
                    "Minimized to the system tray (taskbar ^). Right-click the tray icon -> Exit to quit for real.",
                    LogTag::Normal,
                );
                return;
            }
        }
        self.cleanup();
        // no CancelClose: the window closes after this frame
    }

    pub(crate) fn cleanup(&mut self) {
        self.quitting = true;
        if let Some(w) = self.watcher.take() {
            w.stop();
        }
        if let Some(gw) = self.game_watcher.take() {
            gw.stop();
        }
        self.toast = None;
        #[cfg(windows)]
        {
            self.tray = None; // Drop removes the tray icon
        }
    }

    pub(crate) fn quit(&mut self, ctx: &egui::Context) {
        self.cleanup();
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn check_toast_timeout(&mut self, ctx: &egui::Context) {
        let expired = self
            .toast
            .as_ref()
            .map(|t| t.shown_at.elapsed() >= Duration::from_millis(6000))
            .unwrap_or(false);
        if expired {
            ctx.send_viewport_cmd_to(toast_viewport_id(), egui::ViewportCommand::Close);
            self.toast = None;
        }
    }

    // -------------------------------------------------- tray (Win) ----

    pub(crate) fn tray_tooltip(&self) -> String {
        if self.watching() {
            "Nuage — auto-sync ON".to_string()
        } else {
            "Nuage — auto-sync off".to_string()
        }
    }

    pub(crate) fn update_tray_tooltip(&self) {
        #[cfg(windows)]
        if let Some(t) = &self.tray {
            let _ = t.icon.set_tooltip(Some(self.tray_tooltip()));
            t.auto_item.set_checked(self.watching());
        }
    }

    #[cfg(windows)]
    pub(crate) fn init_tray(&mut self) {
        match build_tray(&self.tray_tooltip(), self.watching()) {
            Ok(t) => {
                self.tray = Some(t);
                self.push_log(
                    "System tray icon active (closing the window minimizes to the tray).",
                    LogTag::Normal,
                );
            }
            Err(e) => {
                self.tray = None;
                self.push_log(
                    &format!("Tray icon unavailable ({e}); closing the window will quit."),
                    LogTag::Warn,
                );
            }
        }
    }

    #[cfg(windows)]
    fn poll_tray(&mut self, ctx: &egui::Context) {
        use tray_icon::TrayIconEvent;
        while let Ok(ev) = tray_icon::TrayIconEvent::receiver().try_recv() {
            match ev {
                TrayIconEvent::Click {
                    button: tray_icon::MouseButton::Left,
                    button_state: tray_icon::MouseButtonState::Up,
                    ..
                }
                | TrayIconEvent::DoubleClick {
                    button: tray_icon::MouseButton::Left,
                    ..
                } => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    self.push_log("Restored from the system tray.", LogTag::Normal);
                }
                _ => {}
            }
        }
        while let Ok(ev) = tray_icon::menu::MenuEvent::receiver().try_recv() {
            let Some(t) = &self.tray else {
                continue;
            };
            if ev.id == *t.show_item.id() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                self.push_log("Restored from the system tray.", LogTag::Normal);
            } else if ev.id == *t.sync_item.id() {
                self.do_sync();
            } else if ev.id == *t.scan_item.id() {
                self.do_scan();
            } else if ev.id == *t.auto_item.id() {
                if self.watching() {
                    self.do_stop_watch();
                } else {
                    self.do_start_watch();
                }
            } else if ev.id == *t.exit_item.id() {
                self.quit(ctx);
            }
        }
    }

    // -------------------------------------------------- actions ----

    pub(crate) fn do_sync(&mut self) {
        self.push_log(&format!("--- sync {} ---", now_string()), LogTag::Normal);
        self.run_bg(true, |tx| {
            let log = worker_log(&tx);
            let mut cfg = config::load_config();
            let env = sync::real_sync_env(&log);
            sync::sync_all(&mut cfg, false, &env, &Default::default());
        });
    }

    pub(crate) fn do_sync_folder(&mut self, key: String) {
        self.push_log(
            &format!("--- sync [{key}] {} ---", now_string()),
            LogTag::Normal,
        );
        self.run_bg(true, move |tx| {
            let log = worker_log(&tx);
            let mut cfg = config::load_config();
            if !cfg.folders.iter().any(|f| f.key == key && !f.path.is_empty()) {
                let _ = tx.send(UiMsg::Log(
                    format!("ERROR: folder {key} not found"),
                    LogTag::Error,
                ));
                return;
            }
            let env = sync::real_sync_env(&log);
            sync::sync_one(&mut cfg, &key, false, &env);
        });
    }

    pub(crate) fn do_scan(&mut self) {
        self.push_log("Scanning for save folders...", LogTag::Normal);
        self.run_bg(false, |tx| {
            let log = worker_log(&tx);
            let cfg = config::load_config();
            let found = detect::scan(&cfg, &log);
            let _ = tx.send(UiMsg::ScanResults(found));
        });
    }

    fn on_scan_results(&mut self, found: Vec<(PathBuf, PathBuf)>) {
        if found.is_empty() {
            self.push_log(
                "Nothing detected. Add a folder manually (➕).",
                LogTag::Normal,
            );
            return;
        }
        let total = found.len();
        let cfg = config::load_config();
        let new = detect::filter_already_watched(found, &cfg);
        let skipped = total - new.len();
        if skipped > 0 {
            self.push_log(
                &format!("{skipped} detected folder(s) already watched — hidden from the list."),
                LogTag::Normal,
            );
        }
        if new.is_empty() {
            self.push_log(
                "Nothing new to add — every detected folder is already watched.",
                LogTag::Ok,
            );
            return;
        }
        self.push_log(
            &format!("{} new folder(s) detected.", new.len()),
            LogTag::Normal,
        );
        self.scan_checked = vec![true; new.len()];
        self.scan_results = Some(new);
    }

    pub(crate) fn add_scanned(&mut self) {
        let Some(results) = self.scan_results.take() else {
            return;
        };
        let checked = std::mem::take(&mut self.scan_checked);
        let mut cfg = config::load_config();
        let log = worker_log(&self.tx);
        let ctx = folders::real_ctx(&log);
        for (i, (_, p)) in results.iter().enumerate() {
            if !checked.get(i).copied().unwrap_or(false) {
                continue;
            }
            let ps = p.to_string_lossy().to_string();
            if !cfg.folders.iter().any(|f| f.path == ps) {
                if let Err(e) = folders::add_folder(&ps, &mut cfg, &ctx) {
                    self.push_log(&format!("ERROR: {e}"), LogTag::Error);
                }
            }
        }
        self.cfg = config::load_config();
    }

    pub(crate) fn do_add(&mut self) {
        let Some(path) = pick_folder("Choose the game's save folder") else {
            return;
        };
        let mut cfg = config::load_config();
        let log = worker_log(&self.tx);
        let ctx = folders::real_ctx(&log);
        match folders::add_folder(&path.to_string_lossy(), &mut cfg, &ctx) {
            Ok(()) => self.cfg = config::load_config(),
            Err(e) => self.error_popup = Some(e),
        }
    }

    pub(crate) fn do_remove(&mut self) {
        let Some(key) = self.selected.clone() else {
            return;
        };
        let path = self
            .cfg
            .folders
            .iter()
            .find(|f| f.key == key)
            .map(|f| f.path.clone())
            .unwrap_or_default();
        self.remove_ignore = true;
        self.remove_dlg = Some((key, path));
    }

    pub(crate) fn confirm_remove(&mut self) {
        let Some((key, _)) = self.remove_dlg.take() else {
            return;
        };
        let ignore = self.remove_ignore;
        let mut cfg = config::load_config();
        let log = worker_log(&self.tx);
        let ctx = folders::real_ctx(&log);
        folders::remove_folder(&key, &mut cfg, &ctx, ignore);
        self.cfg = config::load_config();
    }

    pub(crate) fn do_rename(&mut self) {
        let Some(key) = self.selected.clone() else {
            return;
        };
        self.rename_dlg = Some((key.clone(), key));
    }

    pub(crate) fn confirm_rename(&mut self) {
        let Some((old_key, raw)) = self.rename_dlg.take() else {
            return;
        };
        let new_key = raw.trim().to_string();
        if new_key.is_empty() || new_key == old_key {
            return;
        }
        if new_key.chars().count() > folders::MAX_KEY_LEN {
            self.error_popup = Some(format!(
                "Key too long (max {} chars).",
                folders::MAX_KEY_LEN
            ));
            return;
        }
        if self.cfg.folders.iter().any(|f| f.key == new_key) {
            self.error_popup = Some(format!("Key already in use: {new_key}"));
            return;
        }
        self.push_log(
            &format!("Renaming [{old_key}] -> [{new_key}]..."),
            LogTag::Normal,
        );
        self.run_bg(true, move |tx| {
            let log = worker_log(&tx);
            let mut cfg = config::load_config();
            let ctx = folders::real_ctx(&log);
            if let Err(e) = folders::rename_folder(&old_key, &new_key, &mut cfg, &ctx) {
                let _ = tx.send(UiMsg::Log(format!("ERROR: {e}"), LogTag::Error));
            }
        });
    }

    pub(crate) fn do_clean(&mut self) {
        self.push_log(
            "Cleaning folders (false positives / deleted paths)...",
            LogTag::Normal,
        );
        self.run_bg(true, |tx| {
            let log = worker_log(&tx);
            let mut cfg = config::load_config();
            let ctx = folders::real_ctx(&log);
            folders::clean_config(&mut cfg, &ctx);
        });
    }

    pub(crate) fn do_status(&mut self) {
        self.push_log("--- status (dry-run) ---", LogTag::Normal);
        self.run_bg(false, |tx| {
            let log = worker_log(&tx);
            let mut cfg = config::load_config();
            let env = sync::real_sync_env(&log);
            let keys: Vec<String> = cfg
                .folders
                .iter()
                .filter(|f| !f.path.is_empty())
                .map(|f| f.key.clone())
                .collect();
            for key in keys {
                let r = sync::sync_one(&mut cfg, &key, true, &env);
                let out = r
                    .output
                    .lines()
                    .filter(|ln| !ln.contains("NOTICE") && !ln.contains("Bisync"))
                    .collect::<Vec<_>>()
                    .join("\n");
                let out = out.trim().to_string();
                if out.is_empty() {
                    let _ = tx.send(UiMsg::Log(format!("[{key}] up to date"), LogTag::Normal));
                } else {
                    let _ = tx.send(UiMsg::Log(format!("[{key}] changes:"), LogTag::Normal));
                    let _ = tx.send(UiMsg::Log(out, LogTag::Normal));
                }
            }
        });
    }

    pub(crate) fn do_conflicts(&mut self) {
        self.push_log(
            "Checking for divergent saves (local vs cloud)...",
            LogTag::Normal,
        );
        self.run_bg(false, |tx| {
            let log = worker_log(&tx);
            let cfg = config::load_config();
            let env = sync::real_sync_env(&log);
            let divs = divergence::scan_divergences(&cfg, env.runner, &log);
            let _ = tx.send(UiMsg::Conflicts(divs));
        });
    }

    fn on_conflicts(&mut self, divs: HashMap<String, Divergence>) {
        if divs.is_empty() {
            self.push_log(
                "No divergence detected — local and cloud are consistent.",
                LogTag::Ok,
            );
            return;
        }
        self.push_log(
            &format!("⚠ {} folder(s) have diverged saves.", divs.len()),
            LogTag::Warn,
        );
        self.conflict_key = self
            .cfg
            .folders
            .iter()
            .find(|f| divs.contains_key(&f.key))
            .map(|f| f.key.clone())
            .unwrap_or_default();
        self.conflicts = Some(divs);
    }

    pub(crate) fn resolve_conflict(&mut self, key: String, keep: String) {
        self.conflicts = None;
        self.push_log(
            &format!("Resolving [{key}]: keeping {keep}..."),
            LogTag::Normal,
        );
        self.run_bg(true, move |tx| {
            let log = worker_log(&tx);
            let mut cfg = config::load_config();
            let env = sync::real_sync_env(&log);
            match divergence::resolve_divergence(&mut cfg, &key, &keep, &env) {
                Ok(r) if !r.ok => {
                    let _ = tx.send(UiMsg::Log(
                        format!("ERROR: resolve failed: {}", r.output),
                        LogTag::Error,
                    ));
                }
                Err(e) => {
                    let _ = tx.send(UiMsg::Log(format!("ERROR: {e}"), LogTag::Error));
                }
                _ => {}
            }
        });
    }

    pub(crate) fn do_start_watch(&mut self) {
        if self.watching() {
            return;
        }
        self.push_log("Auto-sync started (watch + periodic sync).", LogTag::Normal);
        let tx = self.tx.clone();
        let log_fn = move |m: &str| {
            let _ = tx.send(UiMsg::Log(m.to_string(), LogTag::Normal));
        };
        let tx2 = self.tx.clone();
        let on_sync = move |_r: &SyncResult| {
            let _ = tx2.send(UiMsg::Refresh);
        };
        let w = Watcher::start(
            Some(self.game_state.clone()),
            Box::new(log_fn),
            Box::new(on_sync),
        );
        self.watcher = Some(Arc::new(w));
        self.update_tray_tooltip();
    }

    pub(crate) fn do_stop_watch(&mut self) {
        if let Some(w) = self.watcher.take() {
            w.stop();
            self.push_log("Auto-sync stop requested...", LogTag::Normal);
        }
        self.update_tray_tooltip();
    }

    pub(crate) fn start_game_watch(&mut self) {
        if self.game_watcher.is_some() || !self.cfg.game_watch {
            return;
        }
        let tx = self.tx.clone();
        let log_fn: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |m: &str| {
            let _ = tx.send(UiMsg::Log(m.to_string(), LogTag::Normal));
        });
        let toast_tx = self.tx.clone();
        let toast_fn: Arc<dyn Fn(&str, &str, &str) + Send + Sync> =
            Arc::new(move |stage: &str, game: &str, key: &str| {
                let _ = toast_tx.send(UiMsg::Toast(
                    stage.to_string(),
                    game.to_string(),
                    key.to_string(),
                ));
            });
        let hooks = watcher::game_session_hooks(self.watcher.clone(), Some(toast_fn), log_fn);
        // Wrap on_start: when the launch was auto-detected (no manual exe),
        // notify the UI so it can propose saving the detected executable.
        let inner_start = hooks.on_start;
        let sug_tx = self.tx.clone();
        let on_start = Box::new(move |key: &str, folder: &FolderEntry, exe: &str| {
            if folder.game_exe.is_none() {
                let _ = sug_tx.send(UiMsg::GameExeDetected(key.to_string(), exe.to_string()));
            }
            inner_start(key, folder, exe);
        }) as Box<dyn Fn(&str, &FolderEntry, &str) + Send>;
        let gw_tx = self.tx.clone();
        let gw = games::GameWatcher::start(
            self.game_state.clone(),
            Box::new(move |m: &str| {
                let _ = gw_tx.send(UiMsg::Log(m.to_string(), LogTag::Normal));
            }),
            on_start,
            hooks.on_stop,
            Box::new(config::load_config),
            Box::new(games::running_processes),
            Box::new(games::build_game_map_real),
        );
        self.game_watcher = Some(gw);
        self.push_log(
            "Game detection active: Nuage will confirm + sync when a watched game launches.",
            LogTag::Normal,
        );
    }

    pub(crate) fn stop_game_watch(&mut self) {
        if let Some(gw) = self.game_watcher.take() {
            gw.stop();
        }
    }

    pub(crate) fn show_toast(&mut self, stage: &str, game: &str, key: &str) {
        // No emoji here on purpose: the toast carries the Nuage logo and a
        // colored accent bar, and emoji glyphs are not guaranteed to exist
        // in egui's bundled fonts (they used to render as tofu boxes).
        let (text, kind) = match stage {
            "launch_sync" => (
                "Fetching the latest saves from the cloud…",
                ToastKind::Info,
            ),
            "launch_ok" => (
                "Saves up to date — Nuage is watching this game. Have fun!",
                ToastKind::Ok,
            ),
            "launch_err" => (
                "Launch sync failed (see log) — saves may conflict.",
                ToastKind::Err,
            ),
            "exit_sync" => ("Sending your saves to the cloud…", ToastKind::Info),
            "exit_ok" => ("Saves backed up to the cloud.", ToastKind::Ok),
            "exit_err" => ("Exit sync failed (see log).", ToastKind::Err),
            other => (other, ToastKind::Info),
        };
        // The folder key is the user-facing game name ("Hollow Knight
        // Silksong"); the path's last component is often an appid folder
        // ("save001"), so prefer the key for the toast title.
        let title = if key.is_empty() { game } else { key };
        self.toast = Some(ToastState {
            title: title.to_string(),
            text: text.to_string(),
            kind,
            shown_at: Instant::now(),
        });
    }

    // -------------------------------------------------- update flow ----

    pub(crate) fn check_updates_bg(&mut self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            match updater::check_for_update(
                env!("CARGO_PKG_VERSION"),
                updater::CHECK_TIMEOUT_SEC,
            ) {
                Ok(Some(info)) => {
                    let _ = tx.send(UiMsg::UpdateAvailable(info));
                }
                Ok(None) => {}
                Err(e) => {
                    applog::app_log(&format!("Update check failed: {e}"));
                }
            }
        });
    }

    fn on_update_available(&mut self, info: UpdateInfo, ctx: &egui::Context) {
        if !info.tag.is_empty() && info.tag == self.cfg.update_skipped {
            return;
        }
        // tray mode: the prompt must be visible
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        if updater::can_self_update() {
            self.update_info = Some(info);
        } else {
            // debug builds (the "from source" equivalent): no self-update
            self.update_url_prompt = Some(info);
        }
    }

    pub(crate) fn skip_update(&mut self, info: &UpdateInfo) {
        self.cfg.update_skipped = info.tag.clone();
        let _ = config::save_config(&self.cfg);
        self.push_log(
            &format!(
                "Version {} skipped — no prompt for it again (config key: update_skipped).",
                info.tag
            ),
            LogTag::Normal,
        );
    }

    pub(crate) fn download_update(&mut self, info: UpdateInfo) {
        self.push_log(
            &format!("Downloading Nuage {}...", info.tag),
            LogTag::Normal,
        );
        self.run_bg(false, move |tx| {
            let log = worker_log(&tx);
            let last = Arc::new(Mutex::new(0u64));
            let last2 = last.clone();
            let tx2 = tx.clone();
            let progress = move |received: u64, total: u64| {
                if total > 0 {
                    let step = (received * 100 / total) / 25;
                    let mut l = last2.lock().unwrap_or_else(|e| e.into_inner());
                    if step > *l {
                        *l = step;
                        let _ = tx2.send(UiMsg::Log(
                            format!("  {}%", received * 100 / total),
                            LogTag::Normal,
                        ));
                    }
                }
            };
            match updater::download_update(&info, None, &progress, &log) {
                Ok(path) => {
                    let _ = tx.send(UiMsg::UpdateReady(path, info));
                }
                Err(e) => {
                    let _ = tx.send(UiMsg::Log(format!("Update failed: {e}"), LogTag::Error));
                }
            }
        });
    }

    pub(crate) fn confirm_restart(&mut self) {
        let Some((path, info)) = self.update_ready.take() else {
            return;
        };
        let log = worker_log(&self.tx);
        if updater::apply_update(&path, &log) {
            self.push_log("Restarting to apply the update...", LogTag::Normal);
            self.pending_quit_at = Some(Instant::now() + Duration::from_millis(300));
        } else {
            self.push_log(
                &format!(
                    "Could not apply the update automatically — install it manually from {}",
                    info.url
                ),
                LogTag::Error,
            );
        }
    }

    // -------------------------------------------------- settings ----

    pub(crate) fn open_settings(&mut self) {
        self.settings_error = None;
        self.settings = Some(SettingsState::from_cfg(&self.cfg));
    }

    pub(crate) fn save_settings(&mut self) {
        let Some(st) = self.settings.take() else {
            return;
        };
        let provider = st.provider.trim().to_string();
        if provider.is_empty() {
            self.settings_error = Some("Please choose a provider / rclone remote.".to_string());
            self.settings = Some(st);
            return;
        }
        let local_path = st.local_path.trim().to_string();
        if provider == "local" && local_path.is_empty() {
            self.settings_error = Some(
                "Please enter the local folder path (or pick another provider).".to_string(),
            );
            self.settings = Some(st);
            return;
        }
        let mut cfg = self.cfg.clone();
        cfg.remote = join_remote(&provider, &local_path);
        cfg.remote_dir = st.remote_dir.trim().to_string();
        cfg.engine = if st.engine_bisync { "bisync" } else { "copy" }.to_string();
        cfg.conflict_resolve = st.conflict.trim().to_string();
        cfg.compare = st.compare.trim().to_string();
        cfg.watch_debounce_sec = debounce_seconds(&st.debounce);
        cfg.game_roots = games::parse_game_roots(&st.game_roots);
        cfg.interval_sec = period_minutes(&st.period) * 60;
        cfg.auto_sync_on_start = st.auto_sync_on_start;
        cfg.sync_on_start = st.sync_on_start;
        cfg.autostart = st.autostart;
        cfg.minimize_to_tray = st.minimize_to_tray;
        cfg.start_minimized = st.start_minimized;
        cfg.manifest_lookup = st.manifest_lookup;
        cfg.game_watch = st.game_watch;
        cfg.game_toast = st.game_toast;
        cfg.update_check = st.update_check;
        if let Err(e) = config::save_config(&cfg) {
            self.error_popup = Some(e.to_string());
            return;
        }
        self.cfg = config::load_config();
        let log = worker_log(&self.tx);
        autostart::set_autostart(self.cfg.autostart, &log);
        #[cfg(windows)]
        {
            if self.cfg.minimize_to_tray && self.tray.is_none() {
                self.init_tray();
            } else if !self.cfg.minimize_to_tray && self.tray.is_some() {
                self.tray = None;
                self.push_log(
                    "System tray icon removed (closing the window will quit).",
                    LogTag::Normal,
                );
            }
        }
        if self.cfg.game_watch {
            self.start_game_watch();
        } else {
            self.stop_game_watch();
        }
        self.update_tray_tooltip();
        self.push_log("Settings saved.", LogTag::Normal);
    }

    // -------------------------------------------------- game exe ----

    /// A game launch was auto-detected for a folder with no manual exe:
    /// persist the suggestion (survives restarts) so the GUI can propose
    /// saving it. Runs on the UI thread (message from the game watcher).
    pub(crate) fn on_game_exe_detected(&mut self, key: &str, exe: &str) {
        let cfg = config::load_config();
        if !cfg.folders.iter().any(|f| f.key == key) {
            return;
        }
        // Resolve the full path when the exe lives in a scanned game root
        // or Steam install; fall back to the normalized name otherwise.
        let resolved = games::resolve_exe_path(&cfg, key, exe).unwrap_or_else(|| exe.to_string());
        let mut cfg = cfg;
        let Some(f) = cfg.folders.iter_mut().find(|f| f.key == key) else {
            return;
        };
        if !games::should_suggest_exe(f, &resolved) {
            return;
        }
        if games::detected_suggestion(f).as_deref() == Some(resolved.as_str()) {
            return; // already persisted
        }
        f.extra.insert(
            games::DETECTED_EXE_KEY.to_string(),
            Value::String(resolved.clone()),
        );
        if let Err(e) = config::save_config(&cfg) {
            self.error_popup = Some(format!("Could not save config: {e}"));
            return;
        }
        self.cfg = config::load_config();
        self.push_log(
            &format!("Executable detected for [{key}]: {resolved} — proposal shown (or right-click → Set exe…)."),
            LogTag::Normal,
        );
    }

    /// First folder with a pending detected-exe suggestion (drives the
    /// proposal dialog and the Executable column).
    pub(crate) fn pending_exe_suggestion(&self) -> Option<(String, String)> {
        self.cfg.folders.iter().find_map(|f| {
            if f.path.is_empty() {
                return None;
            }
            games::detected_suggestion(f).map(|exe| (f.key.clone(), exe))
        })
    }

    /// Proposal accepted: save the detected exe as the folder's manual
    /// game_exe (detection keeps working either way) and clear the suggestion.
    pub(crate) fn exe_suggestion_use(&mut self, key: &str, exe: &str) {
        self.set_manual_exe(key, exe);
    }

    /// Set the manual game executable (full path or bare name) for a folder,
    /// clearing any pending detected suggestion / decline. Used by the
    /// proposal dialog and the right-click "Set exe…" action.
    pub(crate) fn set_manual_exe(&mut self, key: &str, exe: &str) {
        let mut cfg = config::load_config();
        let log = worker_log(&self.tx);
        let ctx = folders::real_ctx(&log);
        match folders::set_game_exe(key, &[exe.to_string()], &mut cfg, &ctx) {
            Ok(()) => {
                let mut cfg2 = config::load_config();
                if let Some(f) = cfg2.folders.iter_mut().find(|f| f.key == key) {
                    f.extra.remove(games::DETECTED_EXE_KEY);
                    f.extra.remove(games::DECLINED_EXE_KEY);
                    let _ = config::save_config(&cfg2);
                }
                self.cfg = config::load_config();
                self.push_log(
                    &format!("Game executable saved for [{key}]: {exe}"),
                    LogTag::Normal,
                );
            }
            Err(e) => self.error_popup = Some(e),
        }
    }

    /// Best known executable path for a folder (display map first, then raw
    /// manual entries). None when only a bare name is known.
    pub(crate) fn exe_path_for(&self, key: &str) -> Option<String> {
        if let Some((t, _)) = self.exe_map.get(key) {
            if t.contains('/') || t.contains('\\') {
                return Some(t.clone());
            }
        }
        self.cfg
            .folders
            .iter()
            .find(|f| f.key == key)
            .and_then(|f| {
                games::manual_exes(f)
                    .into_iter()
                    .find(|e| e.contains('/') || e.contains('\\'))
            })
    }

    /// Proposal ignored: drop the suggestion and remember the decline so
    /// this exact exe is not proposed again.
    pub(crate) fn exe_suggestion_ignore(&mut self, key: &str, exe: &str) {
        let mut cfg = config::load_config();
        if let Some(f) = cfg.folders.iter_mut().find(|f| f.key == key) {
            f.extra.remove(games::DETECTED_EXE_KEY);
            f.extra.insert(
                games::DECLINED_EXE_KEY.to_string(),
                Value::String(exe.to_string()),
            );
            if let Err(e) = config::save_config(&cfg) {
                self.error_popup = Some(format!("Could not save config: {e}"));
                return;
            }
        }
        self.cfg = config::load_config();
        self.push_log(
            &format!("Executable suggestion ignored for [{key}]: {exe}"),
            LogTag::Normal,
        );
    }

    // -------------------------------------------------- UI: chrome ----

    fn ui_menubar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::menu::bar(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.button("Add folder…").clicked() {
                    self.do_add();
                    ui.close_menu();
                }
                let can_remove = self.selected.is_some();
                if ui
                    .add_enabled(can_remove, egui::Button::new("Remove folder…"))
                    .clicked()
                {
                    self.do_remove();
                    ui.close_menu();
                }
                ui.separator();
                if ui.button("Settings…").clicked() {
                    self.open_settings();
                    ui.close_menu();
                }
                ui.separator();
                if ui.button("Exit").clicked() {
                    self.quit(ctx);
                    ui.close_menu();
                }
            });
            ui.menu_button("Edit", |ui| {
                let can_rename = self.selected.is_some();
                if ui
                    .add_enabled(can_rename, egui::Button::new("Rename…"))
                    .clicked()
                {
                    self.do_rename();
                    ui.close_menu();
                }
                if ui.button("Clean watched list…").clicked() {
                    self.do_clean();
                    ui.close_menu();
                }
            });
            ui.menu_button("Tools", |ui| {
                if ui.button("Scan for saves…").clicked() {
                    self.do_scan();
                    ui.close_menu();
                }
                if ui.button("Sync now").clicked() {
                    self.do_sync();
                    ui.close_menu();
                }
                if ui.button("Status (dry-run)").clicked() {
                    self.do_status();
                    ui.close_menu();
                }
                if ui.button("Conflicts…").clicked() {
                    self.do_conflicts();
                    ui.close_menu();
                }
                ui.separator();
                let mut auto = self.watching();
                if ui.checkbox(&mut auto, "Auto-sync").changed() {
                    if auto {
                        self.do_start_watch();
                    } else {
                        self.do_stop_watch();
                    }
                }
            });
            ui.menu_button("Help", |ui| {
                if ui.button("Check for updates…").clicked() {
                    self.check_updates_bg();
                    ui.close_menu();
                }
                ui.separator();
                if ui.button("Open log file").clicked() {
                    if let Err(e) = util::open_path(&applog::log_path()) {
                        self.error_popup = Some(format!("Could not open the log file: {e}"));
                    }
                    ui.close_menu();
                }
                if ui.button("Open config folder").clicked() {
                    if let Err(e) = util::open_path(&config::config_dir()) {
                        self.error_popup =
                            Some(format!("Could not open the config folder: {e}"));
                    }
                    ui.close_menu();
                }
                ui.separator();
                if ui.button("About Nuage").clicked() {
                    self.show_about = true;
                    ui.close_menu();
                }
            });
        });

        // keyboard accelerators (main window only, no dialog open, no
        // text field focused)
        if self.no_dialog_open() && ctx.memory(|m| m.focused().is_none()) {
            let (f5, ctrl_n, del, f2, ctrl_q) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::F5),
                    i.modifiers.ctrl && i.key_pressed(egui::Key::N),
                    i.key_pressed(egui::Key::Delete),
                    i.key_pressed(egui::Key::F2),
                    i.modifiers.ctrl && i.key_pressed(egui::Key::Q),
                )
            });
            if f5 {
                self.do_sync();
            }
            if ctrl_n {
                self.do_add();
            }
            if del {
                self.do_remove();
            }
            if f2 {
                self.do_rename();
            }
            if ctrl_q {
                self.quit(ctx);
            }
        }
    }

    fn ui_toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let watching = self.watching();
            if ui
                .add(egui::Button::new("🔄 Sync now"))
                .on_hover_text("Run a two-way sync now (pull + push) — F5")
                .clicked()
            {
                self.do_sync();
            }
            if ui
                .add_enabled(!watching, egui::Button::new("▶ Auto-sync"))
                .on_hover_text("Start auto-sync: watch the save folders + periodic sync")
                .clicked()
            {
                self.do_start_watch();
            }
            if ui
                .add_enabled(watching, egui::Button::new("⏹ Stop"))
                .on_hover_text("Stop auto-sync (watching + periodic sync)")
                .clicked()
            {
                self.do_stop_watch();
            }
        });
    }

    fn ui_central(&mut self, ui: &mut egui::Ui) {
        // No header row: the window title bar already says "Nuage", and the
        // logo + subtitle only took vertical space (user request).
        ui.add_space(4.0);
        ui.label(egui::RichText::new("📁 Watched folders").strong());

        let folders: Vec<FolderEntry> = self.cfg.folders.clone();
        let selected = self.selected.clone();
        let mut clicked_key: Option<String> = None;
        let visible = folders.iter().filter(|f| !f.path.is_empty()).count();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new("folders_grid")
                    .striped(true)
                    .num_columns(4)
                    .show(ui, |ui| {
                        ui.strong("Key");
                        ui.strong("Path");
                        ui.strong("Executable path");
                        ui.strong("State");
                        ui.end_row();
                        let running = self.game_state.active_map();
                        for f in folders.iter().filter(|f| !f.path.is_empty()) {
                            let sel = selected.as_deref() == Some(f.key.as_str());
                            let state = if f.resynced { "synced" } else { "resync" };
                            let entry = self
                                .exe_map
                                .get(f.key.as_str())
                                .map(|(t, s)| (t.as_str(), *s));
                            let (exe_text, exe_weak, exe_hover) = games::exe_cell(
                                entry,
                                running.get(f.key.as_str()).map(|s| s.as_str()),
                                &self.exe_norm2path,
                            );
                            // Ellipsize long keys/paths so the State column
                            // stays visible; full text on hover.
                            let r1 = ui
                                .selectable_label(sel, ellipsize(&f.key, 30))
                                .on_hover_text(&f.key);
                            let r2 = ui
                                .selectable_label(sel, ellipsize(&f.path, 48))
                                .on_hover_text(&f.path);
                            let exe_shown = ellipsize(&exe_text, 44);
                            let exe_label = if exe_weak {
                                egui::RichText::new(&exe_shown).weak()
                            } else {
                                egui::RichText::new(&exe_shown)
                            };
                            let r3 = ui
                                .selectable_label(sel, exe_label)
                                .on_hover_text(format!("{exe_text}\n{exe_hover}"));
                            let r4 = ui.selectable_label(sel, state);
                            if r1.clicked() || r2.clicked() || r3.clicked() || r4.clicked() {
                                clicked_key = Some(f.key.clone());
                            }
                            // right-click anywhere on the row opens the same menu
                            for r in [&r1, &r2, &r3, &r4] {
                                r.context_menu(|ui| {
                                    self.folder_context_menu(ui, &f.key, &f.path)
                                });
                            }
                            ui.end_row();
                        }
                    });
            });
        if let Some(key) = clicked_key {
            self.selected = Some(key);
        }
        if visible == 0 {
            ui.label(
                egui::RichText::new(
                    "No folder watched yet — use File → Add folder… or Tools → Scan for saves…",
                )
                .weak(),
            );
            ui.label(
                egui::RichText::new(
                    "First run? Open File → Settings… to connect your cloud first.",
                )
                .weak()
                .small(),
            );
        }
    }

    /// Right-click menu on a watched-folder row (any column).
    fn folder_context_menu(&mut self, ui: &mut egui::Ui, key: &str, path: &str) {
        if ui.button("Sync now").clicked() {
            self.do_sync_folder(key.to_string());
            ui.close_menu();
        }
        ui.separator();
        if ui.button("Open save folder").clicked() {
            if let Err(e) = util::open_path(std::path::Path::new(path)) {
                self.error_popup = Some(format!("Could not open the folder: {e}"));
            }
            ui.close_menu();
        }
        if ui.button("Copy path").clicked() {
            ui.ctx().copy_text(path.to_string());
            ui.close_menu();
        }
        ui.separator();
        let exe_path = self.exe_path_for(key);
        if ui
            .add_enabled(exe_path.is_some(), egui::Button::new("Open exe folder"))
            .on_hover_text("Open the folder containing the game executable")
            .clicked()
        {
            if let Some(p) = &exe_path {
                match std::path::Path::new(p).parent().map(|d| d.to_path_buf()) {
                    Some(d) => {
                        if let Err(e) = util::open_path(&d) {
                            self.error_popup =
                                Some(format!("Could not open the exe folder: {e}"));
                        }
                    }
                    None => self.error_popup = Some("No exe folder to open".to_string()),
                }
            }
            ui.close_menu();
        }
        if ui
            .button("Set exe…")
            .on_hover_text("Pick the game executable file (stored as a full path)")
            .clicked()
        {
            if let Some(p) = pick_exe_file("Select the game executable") {
                self.set_manual_exe(key, &p.to_string_lossy());
            }
            ui.close_menu();
        }
        if ui
            .add_enabled(exe_path.is_some(), egui::Button::new("Copy exe path"))
            .on_hover_text("Copy the game executable path to the clipboard")
            .clicked()
        {
            if let Some(p) = &exe_path {
                ui.ctx().copy_text(p.clone());
            }
            ui.close_menu();
        }
        ui.separator();
        if ui.button("Rename…").clicked() {
            self.selected = Some(key.to_string());
            self.do_rename();
            ui.close_menu();
        }
        ui.separator();
        if ui.button("Remove from list…").clicked() {
            self.selected = Some(key.to_string());
            self.do_remove();
            ui.close_menu();
        }
    }

    fn ui_log_panel(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("📜 Log").strong());
            if ui
                .small_button("Clear view")
                .on_hover_text("Clear the log pane — the log file on disk is kept")
                .clicked()
            {
                self.log_lines.clear();
            }
        });
        let lines: Vec<(String, LogTag)> = self.log_lines.clone();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for (msg, tag) in &lines {
                    let mut text = egui::RichText::new(msg).monospace().size(11.0);
                    if *tag != LogTag::Normal {
                        text = text.color(tag.color());
                    }
                    ui.label(text);
                }
            });
    }

    fn ui_status(&mut self, ui: &mut egui::Ui) {
        ui.add_space(2.0);
        let n = self.cfg.folders.iter().filter(|f| !f.path.is_empty()).count();
        let auto = if self.watching() {
            "auto-sync ON"
        } else {
            "auto-sync off"
        };
        let mins = (self.cfg.interval_sec / 60).max(1);
        ui.horizontal(|ui| {
            ui.label(format!(
                "Cloud: {}:{}   |   engine: {}   |   {n} folder(s)   |   {auto} (every {mins} min)",
                self.cfg.remote, self.cfg.remote_dir, self.cfg.engine
            ));
            if let Some(q) = sync::cached_quota() {
                if let Some(pct) = q.pct {
                    let label = if q.source == "cloud" { "cloud" } else { "disk" };
                    let total = q
                        .total
                        .map(|t| sync::fmt_bytes(Some(t as f64)))
                        .unwrap_or_default();
                    let warn = pct >= sync::QUOTA_WARN_PCT;
                    let txt = format!(
                        "   |   {label}: {pct:.0}% full ({}/{total}){}",
                        sync::fmt_bytes(Some(q.used as f64)),
                        if warn { " ⚠" } else { "" }
                    );
                    let mut rt = egui::RichText::new(txt);
                    if warn {
                        // storage almost full: make it impossible to miss
                        rt = rt
                            .color(egui::Color32::from_rgb(0xf3, 0x8b, 0xa8))
                            .strong();
                    }
                    let resp = ui.label(rt);
                    if warn {
                        resp.on_hover_text(
                            "Storage almost full — free some space or pick another cloud root folder",
                        );
                    }
                }
            }
            ui.label(format!("   |   config: {}", config::config_path().display()));
        });
    }
}

// ---------------------------------------------------- formatting ----

pub(crate) fn fmt_mtime(ts: f64) -> String {
    if ts <= 0.0 {
        return "unknown".to_string();
    }
    chrono::DateTime::from_timestamp(ts as i64, 0)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| "unknown".to_string())
}

pub(crate) fn fmt_size(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    }
}

pub(crate) fn fmt_duration(seconds: f64) -> String {
    if seconds < 60.0 {
        format!("{}s", seconds as i64)
    } else if seconds < 3600.0 {
        format!("{}min", (seconds / 60.0) as i64)
    } else if seconds < 86400.0 {
        format!("{}h", (seconds / 3600.0) as i64)
    } else {
        format!("{}d", (seconds / 86400.0) as i64)
    }
}

/// Shorten a string to `max_chars` characters with a trailing ellipsis,
/// so table columns stay within the window (full text on hover).
pub(crate) fn ellipsize(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let kept: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{kept}…")
}

// ---------------------------------------------------- eframe glue ----

impl eframe::App for GuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.quitting {
            // cleanup done; let the close proceed
            return;
        }
        self.drain_messages(ctx);
        #[cfg(windows)]
        self.poll_tray(ctx);
        self.handle_close(ctx);
        if self.quitting {
            return;
        }
        self.run_startup_tasks();
        if self.quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        // dev/testing hook: NUAGE_DEV_SETTINGS=1 auto-opens the settings
        // window on the first frame (used by the GUI smoke tests; inert
        // unless the env var is set). The value "dirty" also flags unsaved
        // changes so the guard banner is visible in the smoke tests.
        if !self.dev_settings_opened && std::env::var_os("NUAGE_DEV_SETTINGS").is_some() {
            self.dev_settings_opened = true;
            self.open_settings();
            if std::env::var("NUAGE_DEV_SETTINGS").as_deref() == Ok("dirty") {
                if let Some(st) = self.settings.as_mut() {
                    st.remote_dir.push('x');
                }
                self.settings_confirm_discard = true;
            }
        }
        self.check_toast_timeout(ctx);

        egui::TopBottomPanel::top("menubar").show(ctx, |ui| {
            self.ui_menubar(ui, ctx);
        });
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            self.ui_toolbar(ui);
        });
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            self.ui_status(ui);
        });
        egui::TopBottomPanel::bottom("log")
            .default_height(180.0)
            .resizable(true)
            .show(ctx, |ui| {
                self.ui_log_panel(ui);
            });
        egui::CentralPanel::default().show(ctx, |ui| {
            self.ui_central(ui);
        });

        self.ui_dialogs(ctx);
        self.ui_toast(ctx);

        // poll the worker channels ~5x/second, like the Tk `after(200)` loop
        ctx.request_repaint_after(Duration::from_millis(200));
    }
}

/// Launch the GUI (the no-args / `gui` entry point, like savesync.py).
pub fn run() -> Result<(), String> {
    let cfg = config::load_config();
    let start_minimized = cfg!(windows) && cfg.minimize_to_tray && cfg.start_minimized;
    let mut vp = egui::ViewportBuilder::default()
        .with_title("Nuage")
        .with_inner_size([960.0, 600.0])
        .with_min_inner_size([700.0, 500.0])
        .with_visible(!start_minimized);
    if let Ok(icon) =
        eframe::icon_data::from_png_bytes(include_bytes!("../../packaging/icons/app-256.png"))
    {
        vp = vp.with_icon(Arc::new(icon));
    }
    let options = eframe::NativeOptions {
        viewport: vp,
        ..Default::default()
    };
    eframe::run_native(
        "Nuage",
        options,
        Box::new(move |cc| {
            // egui 0.28 does not decode images by itself: without these
            // loaders, runtime images (About dialog logo) render as a red
            // warning placeholder.
            egui_extras::install_image_loaders(&cc.egui_ctx);
            Ok(Box::new(GuiApp::new(cfg)) as Box<dyn eframe::App>)
        }),
    )
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_state_dirty_tracking() {
        let cfg = Config::default();
        let st = SettingsState::from_cfg(&cfg);
        // untouched state matches the config -> not dirty
        assert!(!st.is_dirty(&cfg));
        // any edited field -> dirty
        let mut edited = SettingsState::from_cfg(&cfg);
        edited.remote_dir = "OtherRoot/".to_string();
        assert!(edited.is_dirty(&cfg));
        let mut edited = SettingsState::from_cfg(&cfg);
        edited.game_watch = !cfg.game_watch;
        assert!(edited.is_dirty(&cfg));
        let mut edited = SettingsState::from_cfg(&cfg);
        edited.period = "10 minutes".to_string();
        if edited.period != st.period {
            assert!(edited.is_dirty(&cfg));
        }
        // editing back to the original value -> clean again
        let mut edited = SettingsState::from_cfg(&cfg);
        edited.remote_dir = "changed".to_string();
        edited.remote_dir = st.remote_dir.clone();
        assert!(!edited.is_dirty(&cfg));
    }

    #[test]
    fn toast_kind_colors_are_distinct() {
        assert_ne!(ToastKind::Info.color(), ToastKind::Ok.color());
        assert_ne!(ToastKind::Ok.color(), ToastKind::Err.color());
        assert_ne!(ToastKind::Info.color(), ToastKind::Err.color());
    }

    #[test]
    fn period_labels_match_python() {
        assert_eq!(period_label(1), "1 minute");
        assert_eq!(period_label(60), "1 hour");
        assert_eq!(period_label(180), "3 hours");
        assert_eq!(period_label(5), "5 minutes  (recommended)");
        assert_eq!(period_label(10), "10 minutes");
    }

    #[test]
    fn period_minutes_parses_labels() {
        assert_eq!(period_minutes("1 hour"), 60);
        assert_eq!(period_minutes("3 hours"), 180);
        assert_eq!(period_minutes("5 minutes  (recommended)"), 5);
        assert_eq!(period_minutes("10 minutes"), 10);
        assert_eq!(period_minutes("garbage"), RECOMMENDED_PERIOD_MIN);
        assert_eq!(period_minutes(""), RECOMMENDED_PERIOD_MIN);
    }

    #[test]
    fn debounce_labels_and_parsing() {
        assert_eq!(debounce_label(3), "3 s  (recommended)");
        assert_eq!(debounce_label(10), "10 s");
        assert_eq!(debounce_seconds("3 s  (recommended)"), 3);
        assert_eq!(debounce_seconds("10 s"), 10);
        assert_eq!(debounce_seconds("x"), RECOMMENDED_DEBOUNCE_SEC);
    }

    #[test]
    fn remote_split_and_join() {
        assert_eq!(
            split_remote("local:/mnt/cloud"),
            ("local".to_string(), "/mnt/cloud".to_string())
        );
        assert_eq!(
            split_remote("onedrive"),
            ("onedrive".to_string(), String::new())
        );
        assert_eq!(join_remote("local", "/mnt/cloud"), "local:/mnt/cloud");
        assert_eq!(join_remote("onedrive", ""), "onedrive");
        let (p, path) = split_remote("local:C:\\cloud");
        assert_eq!(join_remote(&p, &path), "local:C:\\cloud");
    }

    #[test]
    fn readonly_values_keep_custom_current() {
        let v = readonly_values(&PROVIDER_CHOICES, "onedrive");
        assert_eq!(v.len(), 6);
        let v = readonly_values(&PROVIDER_CHOICES, "my-custom-remote");
        assert_eq!(v.len(), 7);
        assert_eq!(v[0], "my-custom-remote");
        let v = readonly_values(&PROVIDER_CHOICES, "");
        assert_eq!(v.len(), 6);
    }

    #[test]
    fn fmt_helpers() {
        assert_eq!(fmt_size(512), "512 B");
        assert_eq!(fmt_size(2048), "2.0 KB");
        assert_eq!(fmt_size(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(fmt_duration(30.0), "30s");
        assert_eq!(fmt_duration(150.0), "2min");
        assert_eq!(fmt_duration(7200.0), "2h");
        assert_eq!(fmt_duration(172800.0), "2d");
        assert_eq!(fmt_mtime(0.0), "unknown");
    }

    #[test]
    fn ellipsize_shortens_long_strings() {
        assert_eq!(ellipsize("short", 10), "short");
        assert_eq!(ellipsize("exactement10", 12), "exactement10");
        let long = "C:\\Users\\bbock\\AppData\\LocalLow\\Team Cherry\\Hollow Knight Silksong";
        let out = ellipsize(long, 20);
        assert_eq!(out.chars().count(), 20);
        assert!(out.ends_with('…'));
        assert!(long.starts_with(&out[..out.len() - '…'.len_utf8()]));
        assert_eq!(ellipsize("", 5), "");
    }

    #[test]
    fn image_loading_requires_installed_loaders() {
        // Without egui_extras::install_image_loaders, runtime images fail to
        // load — egui then renders its red warning placeholder (the bug
        // reported in the header before the loaders were installed).
        let ctx = egui::Context::default();
        let uri = "bytes://test-logo-without-loaders.png";
        ctx.include_bytes(
            uri,
            egui::load::Bytes::Static(include_bytes!(
                "../../packaging/icons/logo-complete-small.png"
            )),
        );
        assert!(ctx
            .try_load_image(uri, egui::load::SizeHint::default())
            .is_err());
    }

    #[test]
    fn about_logo_decodes_with_installed_loaders() {
        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);
        let uri = "bytes://test-logo-with-loaders.png";
        ctx.include_bytes(
            uri,
            egui::load::Bytes::Static(include_bytes!(
                "../../packaging/icons/logo-complete-small.png"
            )),
        );
        let result = ctx
            .try_load_image(uri, egui::load::SizeHint::default())
            .expect("logo must decode once the image loaders are installed");
        match result {
            egui::load::ImagePoll::Ready { image } => {
                assert!(image.size[0] > 0 && image.size[1] > 0);
            }
            egui::load::ImagePoll::Pending { .. } => panic!("logo still pending"),
        }
    }
}
