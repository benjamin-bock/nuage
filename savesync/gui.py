"""Tkinter GUI for Nuage (Windows / Linux / macOS)."""
from __future__ import annotations

import queue
import re
import threading
import tkinter as tk
import time
import webbrowser
from tkinter import filedialog, messagebox, scrolledtext, simpledialog, ttk

from . import __version__
from . import core
from . import tray
from . import updater

# user-facing sync periods (minutes); the recommended default matches core.DEFAULTS
SYNC_PERIODS_MIN = [1, 5, 10, 15, 30, 60, 180]
RECOMMENDED_PERIOD_MIN = 5


def _period_label(minutes: int) -> str:
    if minutes == 1:
        base = "1 minute"
    elif minutes == 60:
        base = "1 hour"
    elif minutes == 180:
        base = "3 hours"
    else:
        base = f"{minutes} minutes"
    if minutes == RECOMMENDED_PERIOD_MIN:
        base += "  (recommended)"
    return base


def _period_minutes(label: str) -> int:
    m = re.match(r"\s*(\d+)", label or "")
    return int(m.group(1)) if m else RECOMMENDED_PERIOD_MIN


class SettingsDialog(tk.Toplevel):
    def __init__(self, master, cfg: dict, on_save):
        super().__init__(master)
        self.title("Settings")
        self.cfg = dict(cfg)
        self.on_save = on_save
        self.resizable(False, False)
        self.transient(master)

        rows = [
            ("Provider / rclone remote", "remote",
             "onedrive-local (recommended, no OAuth), onedrive, gdrive, dropbox, icloud, local:<path>"),
            ("Cloud root folder", "remote_dir", ""),
            ("Engine", "engine", "bisync (sync) or copy (backup)"),
            ("Conflicts", "conflict_resolve", "newer / older / larger / smaller"),
            ("rclone compare", "compare", "e.g. size,modtime"),
            ("Save-change sync delay (s)", "watch_debounce_sec",
             "push ~3 s after saves change (e.g. when you stop playing)"),
        ]
        self.vars = {}
        for i, (label, key, hint) in enumerate(rows):
            ttk.Label(self, text=label).grid(row=i, column=0, sticky="w", padx=8, pady=4)
            v = tk.StringVar(value=str(self.cfg.get(key, "")))
            ttk.Entry(self, textvariable=v, width=42).grid(row=i, column=1, padx=8, pady=4)
            if hint:
                ttk.Label(self, text=hint, foreground="gray").grid(row=i, column=2, sticky="w", padx=4)
            self.vars[key] = v

        # friendly two-way sync period (stored as interval_sec)
        i = len(rows)
        ttk.Label(self, text="Sync every").grid(row=i, column=0, sticky="w", padx=8, pady=4)
        minutes = max(1, int(self.cfg.get("interval_sec", core.DEFAULTS["interval_sec"])) // 60)
        values = [_period_label(m) for m in SYNC_PERIODS_MIN]
        if minutes not in SYNC_PERIODS_MIN:
            values.insert(0, _period_label(minutes))  # keep a custom value selectable
        self.period_var = tk.StringVar(value=_period_label(minutes))
        ttk.Combobox(self, textvariable=self.period_var, state="readonly",
                     width=40, values=values).grid(row=i, column=1, padx=8, pady=4, sticky="w")
        ttk.Label(self, text="periodic two-way sync (pull + push)",
                  foreground="gray").grid(row=i, column=2, sticky="w", padx=4)
        period_row = i

        bools = [
            ("Start auto-sync when the app launches", "auto_sync_on_start",
             "runs in the background: watch + periodic sync"),
            ("Sync on startup (pull cloud -> this PC)", "sync_on_start",
             "one sync when the app opens"),
            ("Launch at startup", "autostart",
             "Windows: Startup folder / Linux: autostart / macOS: Login Items"),
            ("Minimize to tray on close (Windows)", "minimize_to_tray",
             "taskbar ^ icon; Exit in its menu quits for real"),
            ("Start minimized in the tray (Windows)", "start_minimized",
             "no window on launch — just the tray icon (requires minimize to tray)"),
            ("Use online save database (Ludusavi manifest)", "manifest_lookup",
             "MIT database of save locations; downloads ~18 MB once, then offline"),
            ("Detect running games (session sync)", "game_watch",
             "fetch saves when a watched game launches, push them when it exits"),
            ("Show the game confirmation toast", "game_toast",
             "small always-on-top window when a watched game starts/stops"),
            ("Check for updates at startup", "update_check",
             "one request to the GitHub releases API; asks before installing"),
        ]
        self.bvars = {}
        for j, (label, key, hint) in enumerate(bools):
            i = period_row + 1 + j
            v = tk.BooleanVar(value=bool(self.cfg.get(key, core.DEFAULTS.get(key, False))))
            ttk.Checkbutton(self, text=label, variable=v).grid(
                row=i, column=0, columnspan=2, sticky="w", padx=8, pady=4)
            if hint:
                ttk.Label(self, text=hint, foreground="gray").grid(row=i, column=2, sticky="w", padx=4)
            self.bvars[key] = v

        ttk.Button(self, text="Save", command=self._save).grid(
            row=period_row + 1 + len(bools), column=0, columnspan=3, pady=10)

    def _save(self):
        for key, v in self.vars.items():
            val = v.get().strip()
            if key == "watch_debounce_sec":
                val = int(val) if val else core.DEFAULTS[key]
            self.cfg[key] = val
        self.cfg["interval_sec"] = _period_minutes(self.period_var.get()) * 60
        for key, v in self.bvars.items():
            self.cfg[key] = bool(v.get())
        self.on_save(self.cfg)
        self.destroy()


class ScanDialog(tk.Toplevel):
    """List of detected folders, with checkboxes."""

    def __init__(self, master, found: list[tuple], on_add):
        super().__init__(master)
        self.title("Detected save folders")
        self.on_add = on_add
        self.transient(master)
        ttk.Label(self, text=f"{len(found)} folder(s) detected — check the ones to watch:").pack(
            anchor="w", padx=8, pady=4)
        frame = ttk.Frame(self)
        frame.pack(fill="both", expand=True, padx=8)
        self.listbox = tk.Listbox(frame, selectmode="extended", width=100, height=18)
        scroll = ttk.Scrollbar(frame, command=self.listbox.yview)
        self.listbox.configure(yscrollcommand=scroll.set)
        self.listbox.pack(side="left", fill="both", expand=True)
        scroll.pack(side="right", fill="y")
        self.found = found
        for _, p in found:
            self.listbox.insert("end", str(p))
        for i in range(len(found)):
            self.listbox.selection_set(i)
        ttk.Button(self, text="Add selected", command=self._add).pack(pady=8)

    def _add(self):
        sel = self.listbox.curselection()
        self.on_add([self.found[i] for i in sel])
        self.destroy()


class Toast(tk.Toplevel):
    """Small always-on-top notification (NVIDIA Alt+Z style): top-right corner
    of the screen, auto-dismisses after a few seconds, click to dismiss.
    Used to reassure the player that Nuage is watching the launched game."""

    WIDTH, HEIGHT = 340, 96
    DISMISS_MS = 6000
    BG = "#1e1e2e"
    FG_TITLE = "#89dceb"
    FG_OK = "#a6e3a1"
    FG_ERR = "#f38ba8"

    def __init__(self, master, title: str, text: str, ok: bool = True):
        super().__init__(master)
        self.overrideredirect(True)
        self.attributes("-topmost", True)
        try:
            self.attributes("-toolwindow", True)  # no taskbar entry (Windows)
        except tk.TclError:
            pass
        x = max(0, self.winfo_screenwidth() - self.WIDTH - 24)
        self.geometry(f"{self.WIDTH}x{self.HEIGHT}+{x}+48")
        self.configure(bg=self.BG)
        self._after_id = None
        frame = tk.Frame(self, bg=self.BG, padx=14, pady=10)
        frame.pack(fill="both", expand=True)
        self.title_lbl = tk.Label(frame, text=title, bg=self.BG, fg=self.FG_TITLE,
                                  font=("Segoe UI", 10, "bold"), anchor="w")
        self.title_lbl.pack(fill="x")
        self.text_lbl = tk.Label(frame, text=text, bg=self.BG,
                                 fg=self.FG_OK if ok else self.FG_ERR,
                                 font=("Segoe UI", 9), anchor="w", justify="left",
                                 wraplength=self.WIDTH - 34)
        self.text_lbl.pack(fill="x", pady=(5, 0))
        for w in (self, frame, self.title_lbl, self.text_lbl):
            w.bind("<Button-1>", lambda e: self.dismiss())
        self._schedule_dismiss()

    def set_text(self, text: str, ok: bool = True, title: str | None = None):
        if title is not None:
            self.title_lbl.config(text=title)
        self.text_lbl.config(text=text, fg=self.FG_OK if ok else self.FG_ERR)
        self._schedule_dismiss()  # restart the auto-dismiss timer
        try:
            self.lift()
        except tk.TclError:
            pass

    def _schedule_dismiss(self):
        if self._after_id is not None:
            self.after_cancel(self._after_id)
        self._after_id = self.after(self.DISMISS_MS, self.dismiss)

    def dismiss(self):
        if self._after_id is not None:
            try:
                self.after_cancel(self._after_id)
            except tk.TclError:
                pass
            self._after_id = None
        try:
            self.destroy()
        except tk.TclError:
            pass


class GameExeDialog(tk.Toplevel):
    """Edit the manual game executable(s) of each watched folder.
    Auto-detection (folder paths + Steam install dirs) works without this;
    this dialog is the 'Add a program' fallback for games it misses."""

    def __init__(self, master, cfg: dict, on_save):
        super().__init__(master)
        self.title("Game executables (detection)")
        self.cfg = cfg
        self.on_save = on_save
        self.transient(master)
        self.geometry("780x340")
        ttk.Label(self, text="Watched folders — set the game's .exe to guarantee detection "
                             "(leave empty for auto-detection only):").pack(
            anchor="w", padx=8, pady=(8, 4))
        cols = ("key", "path", "game_exe")
        self.tree = ttk.Treeview(self, columns=cols, show="headings",
                                 selectmode="browse", height=9)
        for c, w in (("key", 170), ("path", 390), ("game_exe", 200)):
            self.tree.heading(c, text=c)
            self.tree.column(c, width=w)
        self.tree.pack(fill="both", expand=True, padx=8)
        self.tree.bind("<<TreeviewSelect>>", self._on_select)
        bottom = ttk.Frame(self)
        bottom.pack(fill="x", padx=8, pady=8)
        ttk.Label(bottom, text="Game exe(s), comma-separated:").pack(side="left")
        self.exe_var = tk.StringVar()
        ttk.Entry(bottom, textvariable=self.exe_var, width=38).pack(side="left", padx=6)
        ttk.Button(bottom, text="Save", command=self._save).pack(side="left")
        ttk.Button(bottom, text="Clear", command=self._clear).pack(side="left", padx=4)
        ttk.Label(self, text="Examples: terraria.exe, stardew valley.exe — "
                             "see also: CLI 'games' to inspect the detection map").pack(
            anchor="w", padx=8, pady=(0, 8))
        self.refresh()

    def refresh(self):
        self.cfg = core.load_config()
        for item in self.tree.get_children():
            self.tree.delete(item)
        for f in self.cfg.get("folders", []):
            if not f.get("path"):
                continue
            exes = f.get("game_exe") or []
            if isinstance(exes, str):
                exes = [exes]
            self.tree.insert("", "end", iid=f["key"],
                             values=(f["key"], f["path"], ", ".join(exes)))

    def _selected_key(self):
        sel = self.tree.selection()
        return sel[0] if sel else None

    def _on_select(self, _event=None):
        key = self._selected_key()
        if not key:
            return
        f = next((f for f in self.cfg.get("folders", []) if f.get("key") == key), None)
        exes = (f or {}).get("game_exe") or []
        if isinstance(exes, str):
            exes = [exes]
        self.exe_var.set(", ".join(exes))

    def _apply(self, exes: list[str]):
        key = self._selected_key()
        if not key:
            return
        log = getattr(self.master, "log", None) or core.default_log
        try:
            core.set_game_exe(key, exes, log=log)
        except KeyError as e:
            messagebox.showerror("Nuage", str(e))
            return
        self.refresh()
        self.on_save()

    def _save(self):
        self._apply([e.strip() for e in self.exe_var.get().split(",") if e.strip()])

    def _clear(self):
        self.exe_var.set("")
        self._apply([])
class AboutDialog(tk.Toplevel):
    """About box: full logo, version, license and project link."""

    def __init__(self, master):
        super().__init__(master)
        self.title("About Nuage")
        self.resizable(False, False)
        self.transient(master)
        self._logo = None

        logo = core.app_logo()
        if logo:
            try:
                self._logo = tk.PhotoImage(file=logo)
                ttk.Label(self, image=self._logo).pack(padx=20, pady=(18, 10))
            except tk.TclError:
                self._logo = None
        ttk.Label(self, text="Nuage — Cloud Save Sync",
                  font=("TkDefaultFont", 12, "bold")).pack()
        ttk.Label(self, text=f"Version {__version__}").pack(pady=(2, 10))
        ttk.Label(self, text="Bidirectional sync of your PC game saves to your own cloud\n"
                             "(OneDrive, Google Drive, Dropbox…) via rclone bisync.\n"
                             "No account on our side — your saves never leave your cloud.",
                  justify="center", foreground="gray").pack(padx=20, pady=(0, 10))
        ttk.Label(self, text="Free & open source — MIT License\n"
                             "https://github.com/benjamin-bock/nuage",
                  justify="center").pack(pady=(0, 6))
        ttk.Button(self, text="OK", command=self.destroy).pack(pady=(4, 14))


class UpdateDialog(tk.Toplevel):
    """A newer release exists: install (download + restart), skip, or later."""

    def __init__(self, master, info: dict, on_install, on_skip):
        super().__init__(master)
        self.title("Update available")
        self.resizable(False, False)
        self.transient(master)
        self.on_install = on_install
        self.on_skip = on_skip

        ttk.Label(self, text=f"🎉 Nuage {info.get('tag')} is available",
                  font=("TkDefaultFont", 11, "bold")).pack(anchor="w", padx=14, pady=(14, 2))
        ttk.Label(self, text=f"Installed version: {__version__}",
                  foreground="gray").pack(anchor="w", padx=14)
        notes = (info.get("notes") or "").strip()
        if notes:
            box = scrolledtext.ScrolledText(self, width=72, height=10, wrap="word")
            box.insert("1.0", notes[:4000])
            box.configure(state="disabled")
            box.pack(padx=14, pady=(8, 4), fill="both", expand=True)
        btns = ttk.Frame(self)
        btns.pack(fill="x", padx=14, pady=(6, 14))
        ttk.Button(btns, text="⬇ Install and restart",
                   command=self._install).pack(side="left", padx=4)
        ttk.Button(btns, text="Skip this version",
                   command=self._skip).pack(side="left", padx=4)
        ttk.Button(btns, text="Later", command=self.destroy).pack(side="right", padx=4)

    def _install(self):
        self.destroy()
        self.on_install()

    def _skip(self):
        self.destroy()
        self.on_skip()


class App(tk.Tk):
    def __init__(self):
        super().__init__()
        self.title("Nuage")
        self.geometry("960x600")
        self.cfg = core.load_config()
        self.msgq: queue.Queue = queue.Queue()
        self.uibq: queue.Queue = queue.Queue()  # UI actions from worker threads
        self.watcher: core.Watcher | None = None
        self.worker: threading.Thread | None = None
        self.tray = None
        self._icon_img = None
        self.game_state = core.GameState()
        self.game_watcher: core.GameWatcher | None = None
        self.toast: Toast | None = None

        self._build_ui()
        self._set_window_icon()
        self.refresh_tree()
        self._set_status()
        self.after(200, self._drain_queue)
        self.protocol("WM_DELETE_WINDOW", self._on_close)
        if tray.available() and self.cfg.get("minimize_to_tray", True):
            self._init_tray()
            if self.tray is not None and self.cfg.get("start_minimized", False):
                # straight to the tray icon, no window (sync still runs below)
                self.after(100, self.withdraw)
        if self.cfg.get("sync_on_start", True):
            self.after(600, self.do_sync)
        if self.cfg.get("auto_sync_on_start", True):
            self.after(1200, self.do_start_watch)
        if self.cfg.get("game_watch", True):
            self.after(1500, self._start_game_watch)
        if self.cfg.get("update_check", True):
            self.after(2500, self._check_updates_bg)

    def _set_window_icon(self):
        imgs = []
        for size in (64, 256):
            png = core.app_icon("png", size)
            if not png:
                continue
            try:
                imgs.append(tk.PhotoImage(file=png))
            except tk.TclError:
                pass
        if not imgs:
            return
        try:
            self.iconphoto(True, *imgs)  # title bar + taskbar pick the best size
            self._icon_img = imgs  # keep references so Tk keeps the icons
        except tk.TclError:
            pass

    # ------------------------------------------------------------- UI ----
    def _build_ui(self):
        header = ttk.Frame(self)
        header.pack(fill="x", padx=6, pady=(6, 0))
        self._header_logo = None
        logo_png = core.app_icon("png", 48)
        if logo_png:
            try:
                self._header_logo = tk.PhotoImage(file=logo_png)
                logo = ttk.Label(header, image=self._header_logo, cursor="hand2")
                logo.pack(side="left", padx=(0, 8))
                logo.bind("<Button-1>", lambda _e: self.open_about())
            except tk.TclError:
                self._header_logo = None
        ttk.Label(header, text="Nuage",
                  font=("TkDefaultFont", 14, "bold")).pack(side="left")
        ttk.Label(header, text="  Cloud Save Sync — bidirectional game-save sync "
                               "to your own cloud",
                  foreground="gray").pack(side="left")

        toolbar = ttk.Frame(self)
        toolbar.pack(fill="x", padx=6, pady=6)
        self.btn = {}
        for label, cmd in [
            ("⚙ Settings", self.open_settings),
            ("🔎 Scan", self.do_scan),
            ("➕ Add…", self.do_add),
            ("➖ Remove", self.do_remove),
            ("✏ Rename", self.do_rename),
            ("🎮 Game exe…", self.do_game_exe),
            ("🔄 Sync now", self.do_sync),
            ("👁 Status", self.do_status),
            ("🧹 Clean", self.do_clean),
            ("▶ Auto-sync", self.do_start_watch),
            ("⏹ Stop", self.do_stop_watch),
            ("ℹ About", self.open_about),
        ]:
            b = ttk.Button(toolbar, text=label, command=cmd)
            b.pack(side="left", padx=2)
            self.btn[label] = b

        paned = ttk.PanedWindow(self, orient="vertical")
        paned.pack(fill="both", expand=True, padx=6, pady=4)

        top = ttk.Frame(paned)
        paned.add(top, weight=3)
        ttk.Label(top, text="Watched folders:").pack(anchor="w")
        cols = ("key", "path", "state")
        self.tree = ttk.Treeview(top, columns=cols, show="headings", selectmode="browse")
        for c, w in (("key", 200), ("path", 560), ("state", 90)):
            self.tree.heading(c, text=c.capitalize())
            self.tree.column(c, width=w)
        yscroll = ttk.Scrollbar(top, command=self.tree.yview)
        self.tree.configure(yscrollcommand=yscroll.set)
        self.tree.pack(side="left", fill="both", expand=True)
        yscroll.pack(side="right", fill="y")

        bottom = ttk.Frame(paned)
        paned.add(bottom, weight=2)
        ttk.Label(bottom, text="Log:").pack(anchor="w")
        self.log_text = scrolledtext.ScrolledText(bottom, height=12, state="disabled",
                                                  wrap="word", font=("Consolas", 9))
        self.log_text.pack(fill="both", expand=True)
        self.log_text.tag_config("error", foreground="#cc3333")
        self.log_text.tag_config("warn", foreground="#cc8800")
        self.log_text.tag_config("ok", foreground="#228833")

        self.status = ttk.Label(self, text="", anchor="w")
        self.status.pack(fill="x", padx=6, pady=2)

    def _set_status(self):
        r = self.cfg.get("remote", "?")
        rd = self.cfg.get("remote_dir", "")
        n = len([f for f in self.cfg.get("folders", []) if f.get("path")])
        auto = "auto-sync ON" if (self.watcher and self.watcher.is_alive()) else "auto-sync off"
        mins = max(1, int(self.cfg.get("interval_sec", 300)) // 60)
        self.status.config(
            text=f"Cloud: {r}:{rd}   |   engine: {self.cfg.get('engine')}   |   "
                 f"{n} folder(s)   |   {auto} (every {mins} min)   |   "
                 f"config: {core.config_path()}")

    def log(self, msg: str, tag: str | None = None):
        self.msgq.put((msg, tag))
        core.app_log(msg)  # persistent file: visible even in tray mode

    def _drain_queue(self):
        try:
            while True:
                msg, tag = self.msgq.get_nowait()
                self.log_text.configure(state="normal")
                self.log_text.insert("end", msg + "\n", tag)
                self.log_text.see("end")
                self.log_text.configure(state="disabled")
        except queue.Empty:
            pass
        try:
            while True:
                action = self.uibq.get_nowait()
                if action[0] == "toast":
                    self._show_toast(*action[1:])
                elif action[0] == "update":
                    self._show_update_dialog(action[1])
                elif action[0] == "update_ready":
                    self._confirm_restart(*action[1:])
        except queue.Empty:
            pass
        self.after(200, self._drain_queue)

    def refresh_tree(self):
        self.cfg = core.load_config()
        for item in self.tree.get_children():
            self.tree.delete(item)
        for f in self.cfg.get("folders", []):
            if not f.get("path"):
                continue
            state = "synced" if f.get("resynced") else "resync"
            self.tree.insert("", "end", iid=f["key"],
                             values=(f["key"], f["path"], state))
        self._set_status()

    # --------------------------------------------------------- actions ----
    def _run_bg(self, fn, done=None):
        if self.worker and self.worker.is_alive():
            messagebox.showinfo("Nuage", "An operation is already running.")
            return
        self.worker = threading.Thread(target=self._bg_wrap, args=(fn, done), daemon=True)
        self.worker.start()

    def _bg_wrap(self, fn, done):
        try:
            fn()
        except Exception as e:
            self.log(f"ERROR: {e}", "error")
        finally:
            if done:
                self.after(0, done)

    # --------------------------------------------------------- update ----
    def _check_updates_bg(self):
        """One GitHub releases API call on a daemon thread; result via uibq.
        Failures stay silent (log file only): no popup on a network error."""
        def run():
            try:
                info = updater.check_for_update(__version__)
            except Exception as e:
                core.app_log(f"Update check failed: {e}")
                return
            if info:
                self.uibq.put(("update", info))
        threading.Thread(target=run, daemon=True).start()

    def _show_update_dialog(self, info: dict):
        if info.get("tag") and info["tag"] == self.cfg.get("update_skipped"):
            return
        if self.state() == "withdrawn":
            self.deiconify()  # tray mode: the prompt must be visible
        if updater.can_self_update():
            UpdateDialog(self, info,
                         on_install=lambda: self._download_update(info),
                         on_skip=lambda: self._skip_update(info))
            return
        # running from source: no self-update, point to the releases page
        if messagebox.askyesno(
                "Nuage — update available",
                f"Nuage {info.get('tag')} is available (installed: {__version__}).\n\n"
                "Open the releases page to download it?\n"
                "(Automatic install works in the packaged app only.)"):
            webbrowser.open(info.get("url") or updater.RELEASES_PAGE)

    def _skip_update(self, info: dict):
        self.cfg["update_skipped"] = info.get("tag", "")
        core.save_config(self.cfg)
        self.log(f"Version {info.get('tag')} skipped — no prompt for it again "
                 f"(config key: update_skipped).")

    def _download_update(self, info: dict):
        self.log(f"Downloading Nuage {info.get('tag')}...")
        def run():
            last_step = [0]
            def progress(received, total):
                if total:
                    step = (received * 100 // total) // 25
                    if step > last_step[0]:
                        last_step[0] = step
                        self.log(f"  {received * 100 // total}%")
            try:
                path = updater.download_update(info, progress=progress, log=self.log)
            except Exception as e:
                self.log(f"Update failed: {e}", "error")
                return
            self.uibq.put(("update_ready", path, info))
        threading.Thread(target=run, daemon=True).start()

    def _confirm_restart(self, path, info: dict):
        if self.state() == "withdrawn":
            self.deiconify()  # tray mode: the prompt must be visible
        if not messagebox.askyesno(
                "Nuage — update ready",
                f"Nuage {info.get('tag')} has been downloaded.\n\n"
                "Restart now to install it? Nuage closes and reopens automatically."):
            self.log("Update canceled — you will be prompted again at the next start.")
            return
        if updater.apply_update(path, log=self.log):
            self.log("Restarting to apply the update...")
            self.after(300, self._quit)
        else:
            self.log("Could not apply the update automatically — "
                     f"install it manually from {info.get('url')}", "error")

    # ---------------------------------------------------- game sessions ----
    def _start_game_watch(self):
        """Start NVIDIA-style game detection: when a watched game launches,
        Nuage fetches the latest saves, freezes the folder while it runs,
        syncs back on exit and shows a confirmation toast."""
        if self.game_watcher and self.game_watcher.is_alive():
            return
        if not self.cfg.get("game_watch", True):
            return
        on_start, on_stop = core.game_session_hooks(
            watcher_getter=lambda: self.watcher,
            log=self.log,
            toast=self._toast_enqueue,
        )
        self.game_watcher = core.GameWatcher(
            state=self.game_state, on_start=on_start, on_stop=on_stop, log=self.log)
        self.game_watcher.start()
        self.log("Game detection active: Nuage will confirm + sync when a watched game launches.")

    def _stop_game_watch(self):
        if self.game_watcher:
            self.game_watcher.stop()
            self.game_watcher = None

    def _toast_enqueue(self, stage: str, game: str, key: str):
        """Called from GameWatcher/hook threads — marshal to the Tk thread."""
        if not self.cfg.get("game_toast", True):
            return
        self.uibq.put(("toast", stage, game, key))

    def _show_toast(self, stage: str, game: str, key: str):
        texts = {
            "launch_sync": ("🔄 Fetching the latest saves from the cloud…", True),
            "launch_ok": ("✓ Saves up to date — Nuage is watching this game. Have fun!", True),
            "launch_err": ("⚠ Launch sync failed (see log) — saves may conflict.", False),
            "exit_sync": ("🔄 Sending your saves to the cloud…", True),
            "exit_ok": ("✓ Saves backed up to the cloud.", True),
            "exit_err": ("⚠ Exit sync failed (see log).", False),
        }
        text, ok = texts.get(stage, (stage, True))
        title = f"☁ Nuage — {game}"
        try:
            if self.toast is not None and self.toast.winfo_exists():
                self.toast.set_text(text, ok, title=title)
                return
        except tk.TclError:
            self.toast = None
        try:
            self.toast = Toast(self, title, text, ok)
        except tk.TclError:
            self.toast = None

    def do_game_exe(self):
        GameExeDialog(self, self.cfg, on_save=self.refresh_tree)

    def open_settings(self):
        SettingsDialog(self, self.cfg, on_save=self._on_settings_saved)

    def open_about(self):
        AboutDialog(self)

    def _on_settings_saved(self, new_cfg):
        core.save_config(new_cfg)
        self.cfg = core.load_config()
        try:
            core.set_autostart(bool(self.cfg.get("autostart", False)), log=self.log)
        except Exception as e:
            self.log(f"Autostart error: {e}", "error")
        if tray.available():
            if self.cfg.get("minimize_to_tray", True) and self.tray is None:
                self._init_tray()
            elif not self.cfg.get("minimize_to_tray", True) and self.tray is not None:
                self.tray.remove()
                self.tray = None
                self.log("System tray icon removed (closing the window will quit).")
        if self.cfg.get("game_watch", True):
            self._start_game_watch()
        else:
            self._stop_game_watch()
        self._set_status()
        self.log("Settings saved.")

    def do_scan(self):
        self.log("Scanning for save folders...")
        def run():
            found = core.scan()
            self.after(0, lambda: self._show_scan_results(found))
        self._run_bg(run)

    def _show_scan_results(self, found):
        if not found:
            self.log("Nothing detected. Add a folder manually (➕).")
            return
        self.log(f"{len(found)} folder(s) detected.")
        ScanDialog(self, found, on_add=lambda sel: self._add_scanned(sel))

    def _add_scanned(self, sel):
        cfg = core.load_config()
        for root, p in sel:
            if not any(f.get("path") == str(p) for f in cfg.get("folders", [])):
                core.add_folder(str(p), cfg, log=lambda m: self.log(m))
        self.refresh_tree()

    def do_add(self):
        path = filedialog.askdirectory(title="Choose the game's save folder")
        if not path:
            return
        try:
            core.add_folder(path, log=lambda m: self.log(m))
        except FileNotFoundError as e:
            messagebox.showerror("Error", str(e))
        self.refresh_tree()

    def do_remove(self):
        sel = self.tree.selection()
        if not sel:
            return
        key = sel[0]
        if messagebox.askyesno("Remove", f"Stop watching [{key}]?\n"
                                 "(files already in the cloud are kept)"):
            core.remove_folder(key, log=lambda m: self.log(m))
            self.refresh_tree()

    def do_rename(self):
        sel = self.tree.selection()
        if not sel:
            return
        old_key = sel[0]
        new_key = simpledialog.askstring(
            "Rename key",
            f"New name for [{old_key}] (max {core.MAX_KEY_LEN} chars):\n"
            "The cloud folder is moved too; a resync will follow.",
            initialvalue=old_key, parent=self)
        if new_key is None:
            return
        new_key = new_key.strip()
        if not new_key or new_key == old_key:
            return
        if len(new_key) > core.MAX_KEY_LEN:
            messagebox.showerror("Rename failed",
                                 f"Key too long (max {core.MAX_KEY_LEN} chars).")
            return
        if any(f.get("key") == new_key for f in self.cfg.get("folders", [])):
            messagebox.showerror("Rename failed", f"Key already in use: {new_key}")
            return
        self.log(f"Renaming [{old_key}] -> [{new_key}]...")
        self._run_bg(lambda: core.rename_folder(old_key, new_key, log=self.log),
                     done=self.refresh_tree)

    def do_sync(self):
        self.log(f"--- sync {time.strftime('%Y-%m-%d %H:%M:%S')} ---")
        self._run_bg(lambda: core.sync_all(log=self.log), done=self.refresh_tree)

    def do_status(self):
        self.log("--- status (dry-run) ---")
        def run():
            cfg = core.load_config()
            for f in cfg.get("folders", []):
                if not f.get("path"):
                    continue
                r = core.sync_one(cfg, f, dry_run=True)
                out = "\n".join(ln for ln in r["output"].splitlines()
                                if "NOTICE" not in ln and "Bisync" not in ln).strip()
                self.log(f"[{f['key']}] {'up to date' if not out else 'changes:'}")
                if out:
                    self.log(out)
        self._run_bg(run)

    def do_clean(self):
        self.log("Cleaning folders (false positives / deleted paths)...")
        def run():
            core.clean_config(log=self.log)
        self._run_bg(run, done=self.refresh_tree)

    def do_start_watch(self):
        if self.watcher and self.watcher.is_alive():
            return
        self.log("Auto-sync started (watch + periodic sync).")
        self.watcher = core.Watcher(log=self.log, game_state=self.game_state)
        self.watcher.start()
        self._set_status()
        self._update_tray_tooltip()

    def do_stop_watch(self):
        if self.watcher:
            self.watcher.stop()
            self.log("Auto-sync stop requested...")
            self.watcher = None
        self._set_status()
        self._update_tray_tooltip()

    def _init_tray(self):
        try:
            self.tray = tray.TrayIcon(
                tooltip=self._tray_tooltip(),
                on_show=self._restore_from_tray,
                on_sync=self.do_sync,
                on_scan=self.do_scan,
                on_toggle_auto=self._toggle_auto_from_tray,
                on_exit=self._quit,
                is_auto_on=lambda: bool(self.watcher and self.watcher.is_alive()),
                icon_path=core.app_icon("ico"),
            )
            self.tray.create()
            self.tray.start_pump(self)
            self.log("System tray icon active (closing the window minimizes to the tray).")
        except Exception as e:
            self.tray = None
            self.log(f"Tray icon unavailable ({e}); closing the window will quit.", "warn")

    def _tray_tooltip(self) -> str:
        on = bool(self.watcher and self.watcher.is_alive())
        return "Nuage — auto-sync ON" if on else "Nuage — auto-sync off"

    def _update_tray_tooltip(self):
        if self.tray is not None:
            self.tray.set_tooltip(self._tray_tooltip())

    def _restore_from_tray(self):
        self.deiconify()
        try:
            self.lift()
            self.focus_force()
        except tk.TclError:
            pass
        self.log("Restored from the system tray.")

    def _toggle_auto_from_tray(self):
        if self.watcher and self.watcher.is_alive():
            self.do_stop_watch()
        else:
            self.do_start_watch()

    def _quit(self):
        if self.watcher:
            self.watcher.stop()
        self._stop_game_watch()
        if self.toast is not None:
            try:
                self.toast.dismiss()
            except tk.TclError:
                pass
            self.toast = None
        if self.tray:
            self.tray.remove()
            self.tray = None
        self.destroy()

    def _on_close(self):
        if self.tray is not None:
            self.withdraw()
            self.log("Minimized to the system tray (taskbar ^). "
                     "Right-click the tray icon -> Exit to quit for real.")
            return
        self._quit()


def main():
    app = App()
    app.mainloop()


if __name__ == "__main__":
    main()
