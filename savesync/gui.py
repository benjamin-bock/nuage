"""Tkinter GUI for Nuage (Windows / Linux / macOS)."""
from __future__ import annotations

import queue
import re
import threading
import tkinter as tk
import time
import webbrowser
from tkinter import filedialog, font as tkfont, messagebox, scrolledtext, simpledialog, ttk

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
    if not m:
        return RECOMMENDED_PERIOD_MIN
    n = int(m.group(1))
    if re.search(r"\bhours?\b", label or ""):  # "1 hour" / "3 hours" -> minutes
        n *= 60
    return n


# Settings dialog choices (stored values, see core.DEFAULTS). A current config
# value outside these lists stays selectable (see _readonly_values).
PROVIDER_CHOICES = ["onedrive-local", "onedrive", "gdrive", "dropbox", "icloud", "local"]
CONFLICT_CHOICES = ["newer", "older", "larger", "smaller"]
COMPARE_CHOICES = ["size,modtime", "size", "modtime", "checksum", "size,modtime,checksum"]
DEBOUNCE_CHOICES_SEC = [1, 2, 3, 5, 10, 30]
RECOMMENDED_DEBOUNCE_SEC = 3


def split_remote(remote: str) -> tuple[str, str]:
    """Config 'remote' -> (provider choice, local path).

    'local:<path>' -> ('local', '<path>'); anything else (including a custom
    rclone remote name) is returned as the provider choice with an empty path.
    """
    remote = (remote or "").strip()
    if remote.startswith("local:"):
        return "local", remote[len("local:"):].strip()
    return remote, ""


def join_remote(provider: str, local_path: str) -> str:
    """(provider choice, local path) -> config 'remote' ('local' + path -> 'local:<path>')."""
    provider = (provider or "").strip()
    if provider == "local":
        return "local:" + (local_path or "").strip()
    return provider


def _debounce_label(seconds: int) -> str:
    base = f"{seconds} s"
    if seconds == RECOMMENDED_DEBOUNCE_SEC:
        base += "  (recommended)"
    return base


def _debounce_seconds(label: str) -> int:
    m = re.match(r"\s*(\d+)", label or "")
    return int(m.group(1)) if m else RECOMMENDED_DEBOUNCE_SEC


def _readonly_values(choices: list, current: str) -> list:
    """Drop-down values: the predefined choices, plus the current value when it
    is a custom one, so an existing config stays displayable and selectable."""
    values = list(choices)
    if current and current not in values:
        values.insert(0, current)
    return values


class SettingsDialog(tk.Toplevel):
    # boolean options: (label, config key, gray hint)
    BOOLS = [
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

    def __init__(self, master, cfg: dict, on_save):
        super().__init__(master)
        self.title("Settings")
        self.cfg = dict(cfg)
        self.on_save = on_save
        self.resizable(False, False)
        self.transient(master)

        provider, local_path = split_remote(str(self.cfg.get("remote", "")))
        self.provider_var = tk.StringVar(value=provider)
        self.local_path_var = tk.StringVar(value=local_path)
        self.remote_dir_var = tk.StringVar(value=str(self.cfg.get("remote_dir", "")))
        # engine toggle: on = bisync (sync), off = copy (backup)
        self.engine_var = tk.BooleanVar(
            value=str(self.cfg.get("engine", core.DEFAULTS["engine"])) != "copy")
        self.conflict_var = tk.StringVar(
            value=str(self.cfg.get("conflict_resolve", core.DEFAULTS["conflict_resolve"])))
        self.compare_var = tk.StringVar(
            value=str(self.cfg.get("compare", core.DEFAULTS["compare"])))
        try:
            debounce = int(self.cfg.get("watch_debounce_sec", core.DEFAULTS["watch_debounce_sec"]))
        except (TypeError, ValueError):
            debounce = core.DEFAULTS["watch_debounce_sec"]
        self.debounce_var = tk.StringVar(value=_debounce_label(debounce))
        self.game_roots_var = tk.StringVar(value="; ".join(self.cfg.get("game_roots") or []))
        minutes = max(1, int(self.cfg.get("interval_sec", core.DEFAULTS["interval_sec"])) // 60)
        self.period_var = tk.StringVar(value=_period_label(minutes))
        self.bvars = {key: tk.BooleanVar(value=bool(self.cfg.get(key, core.DEFAULTS.get(key, False))))
                      for _, key, _ in self.BOOLS}

        body = ttk.Frame(self, padding=8)
        body.pack(fill="both", expand=True)
        self.body = body

        def add_row(i, label, widget, hint=""):
            ttk.Label(body, text=label).grid(row=i, column=0, sticky="w", padx=(0, 8), pady=4)
            widget.grid(row=i, column=1, sticky="w", padx=(0, 8), pady=4)
            if hint:
                ttk.Label(body, text=hint, foreground="gray").grid(
                    row=i, column=2, sticky="w", pady=4)

        # 0: provider drop-down ("local" reveals the path row below)
        add_row(0, "Provider / rclone remote",
                ttk.Combobox(body, textvariable=self.provider_var, state="readonly", width=40,
                             values=_readonly_values(PROVIDER_CHOICES, provider)),
                "onedrive-local (recommended, no OAuth), onedrive, gdrive, dropbox, icloud, local")

        # 1: local folder path — only visible when the provider is "local"
        lbl = ttk.Label(body, text="Local folder path")
        lbl.grid(row=1, column=0, sticky="w", padx=(0, 8), pady=4)
        path_frame = ttk.Frame(body)
        ttk.Entry(path_frame, textvariable=self.local_path_var, width=36).pack(side="left")
        ttk.Button(path_frame, text="Browse…",
                   command=self._browse_local).pack(side="left", padx=(4, 0))
        path_frame.grid(row=1, column=1, sticky="w", padx=(0, 8), pady=4)
        hint = ttk.Label(body, text="folder on this PC / network drive used as the cloud",
                         foreground="gray")
        hint.grid(row=1, column=2, sticky="w", pady=4)
        self._local_widgets = [lbl, path_frame, hint]

        # 2: cloud root folder (free text)
        add_row(2, "Cloud root folder",
                ttk.Entry(body, textvariable=self.remote_dir_var, width=42),
                "name of the root folder where your save files are stored in the cloud (e.g. 'Nuage/')")

        # 3: engine on/off toggle
        add_row(3, "Engine",
                ttk.Checkbutton(body, text="bisync (two-way sync)", variable=self.engine_var),
                "on = bisync (sync), off = copy (backup — nothing is ever deleted)")

        # 4: conflicts drop-down
        add_row(4, "Conflicts",
                ttk.Combobox(body, textvariable=self.conflict_var, state="readonly", width=40,
                             values=_readonly_values(CONFLICT_CHOICES, self.conflict_var.get())),
                "which side wins when both changed: newer / older / larger / smaller")

        # 5: rclone compare drop-down
        add_row(5, "rclone compare",
                ttk.Combobox(body, textvariable=self.compare_var, state="readonly", width=40,
                             values=_readonly_values(COMPARE_CHOICES, self.compare_var.get())),
                "fields compared to detect changes (e.g. size,modtime)")

        # 6: save-change sync delay drop-down (stored as watch_debounce_sec)
        values = [_debounce_label(s) for s in DEBOUNCE_CHOICES_SEC]
        if debounce not in DEBOUNCE_CHOICES_SEC:
            values.insert(0, _debounce_label(debounce))  # keep a custom value selectable
        add_row(6, "Save-change sync delay",
                ttk.Combobox(body, textvariable=self.debounce_var, state="readonly",
                             width=40, values=values),
                "push ~3 s after saves change (e.g. when you stop playing)")

        # 7: friendly two-way sync period (stored as interval_sec)
        values = [_period_label(m) for m in SYNC_PERIODS_MIN]
        if minutes not in SYNC_PERIODS_MIN:
            values.insert(0, _period_label(minutes))  # keep a custom value selectable
        add_row(7, "Sync every",
                ttk.Combobox(body, textvariable=self.period_var, state="readonly",
                             width=40, values=values),
                "periodic two-way sync (pull + push)")

        # 8: game install folders (free text: ";"-separated paths, no fixed choices)
        roots_frame = ttk.Frame(body)
        ttk.Entry(roots_frame, textvariable=self.game_roots_var, width=34).pack(side="left")
        ttk.Button(roots_frame, text="📂 Browse…",
                   command=self._browse_game_root).pack(side="left", padx=(4, 0))
        add_row(8, "Game install folders", roots_frame,
                f'where games are installed, e.g. {core.game_root_hint()} — scanned to auto-detect game exes')

        # 9+: boolean options
        for j, (label, key, hint) in enumerate(self.BOOLS):
            i = 9 + j
            ttk.Checkbutton(body, text=label, variable=self.bvars[key]).grid(
                row=i, column=0, columnspan=2, sticky="w", pady=4)
            if hint:
                ttk.Label(body, text=hint, foreground="gray").grid(
                    row=i, column=2, sticky="w", pady=4)

        ttk.Button(self, text="Save", command=self._save).pack(pady=(0, 10))

        self._show_local_row(provider == "local")
        self.provider_var.trace_add(
            "write", lambda *_: self._show_local_row(self.provider_var.get() == "local"))

    def _show_local_row(self, show: bool) -> None:
        """Show/hide the local-path row. grid_remove() keeps the row options, so
        re-gridding restores them and the other rows reflow without a gap."""
        for w in self._local_widgets:
            if show:
                w.grid()
            else:
                w.grid_remove()

    def _browse_local(self) -> None:
        opts = {"parent": self, "title": "Choose the local cloud folder"}
        if self.local_path_var.get().strip():
            opts["initialdir"] = self.local_path_var.get().strip()
        d = filedialog.askdirectory(**opts)
        if d:
            self.local_path_var.set(d)

    def _browse_game_root(self) -> None:
        """Folder picker for game install folders: append the chosen folder
        (semicolon-separated, no duplicates)."""
        path = filedialog.askdirectory(parent=self, title="Select a game install folder")
        if not path:
            return
        roots = core.parse_game_roots(self.game_roots_var.get())
        if path.lower() not in [r.lower() for r in roots]:
            roots.append(path)
        self.game_roots_var.set("; ".join(roots))

    def _save(self):
        provider = self.provider_var.get().strip()
        local_path = self.local_path_var.get().strip()
        if not provider:
            messagebox.showerror("Settings", "Please choose a provider / rclone remote.",
                                 parent=self)
            return
        if provider == "local" and not local_path:
            messagebox.showerror("Settings",
                                 "Please enter the local folder path (or pick another provider).",
                                 parent=self)
            return
        self.cfg["remote"] = join_remote(provider, local_path)
        self.cfg["remote_dir"] = self.remote_dir_var.get().strip()
        self.cfg["engine"] = "bisync" if self.engine_var.get() else "copy"
        self.cfg["conflict_resolve"] = self.conflict_var.get().strip()
        self.cfg["compare"] = self.compare_var.get().strip()
        self.cfg["watch_debounce_sec"] = _debounce_seconds(self.debounce_var.get())
        self.cfg["game_roots"] = core.parse_game_roots(self.game_roots_var.get())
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
        ttk.Label(self, text="Examples: terraria.exe, stardew valley.exe — auto-detection also "
                             "scans your game roots (Settings) and Steam installs; "
                             "CLI: games / game-root").pack(anchor="w", padx=8, pady=(0, 8))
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


class ConflictDialog(tk.Toplevel):
    """Steam Cloud-style divergence resolution: show both saves side by side
    with their latest modification date, let the user pick which to keep."""

    def __init__(self, master, divergences: dict[str, dict], on_resolve):
        super().__init__(master)
        self.title("⚠ Save conflicts detected")
        self.geometry("720x480")
        self.transient(master)
        self.divergences = divergences
        self.on_resolve = on_resolve
        self._keys = list(divergences.keys())

        ttk.Label(self, text="Both sides changed independently. Pick which version to keep:",
                  font=("TkDefaultFont", 10, "bold")).pack(anchor="w", padx=12, pady=(10, 4))

        # folder selector if multiple conflicts
        self._sel_var = tk.StringVar(value=self._keys[0] if self._keys else "")
        if len(self._keys) > 1:
            sel_frame = ttk.Frame(self)
            sel_frame.pack(fill="x", padx=12, pady=4)
            ttk.Label(sel_frame, text="Folder:").pack(side="left")
            cb = ttk.Combobox(sel_frame, textvariable=self._sel_var, state="readonly",
                              values=self._keys, width=40)
            cb.pack(side="left", padx=8)
            cb.bind("<<ComboboxSelected>>", lambda e: self._refresh())

        # side-by-side comparison
        compare = ttk.Frame(self)
        compare.pack(fill="both", expand=True, padx=12, pady=8)

        self._local_frame = ttk.LabelFrame(compare, text="💻 This PC (local)")
        self._local_frame.pack(side="left", fill="both", expand=True, padx=(0, 4))
        self._local_text = scrolledtext.ScrolledText(self._local_frame, height=14,
                                                      wrap="word", font=("Consolas", 9),
                                                      state="disabled")
        self._local_text.pack(fill="both", expand=True, padx=4, pady=4)

        self._remote_frame = ttk.LabelFrame(compare, text="☁ Cloud")
        self._remote_frame.pack(side="left", fill="both", expand=True, padx=(4, 0))
        self._remote_text = scrolledtext.ScrolledText(self._remote_frame, height=14,
                                                       wrap="word", font=("Consolas", 9),
                                                       state="disabled")
        self._remote_text.pack(fill="both", expand=True, padx=4, pady=4)

        # action buttons
        btns = ttk.Frame(self)
        btns.pack(fill="x", padx=12, pady=(4, 10))
        ttk.Button(btns, text="💻 Keep local", command=lambda: self._resolve("local")
                   ).pack(side="left", padx=4)
        ttk.Button(btns, text="☁ Keep cloud", command=lambda: self._resolve("remote")
                   ).pack(side="left", padx=4)
        ttk.Button(btns, text="Cancel", command=self.destroy).pack(side="right", padx=4)

        self._refresh()

    @staticmethod
    def _fmt_mtime(ts: float) -> str:
        if not ts:
            return "unknown"
        return time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(ts))

    @staticmethod
    def _fmt_size(n: int) -> str:
        if n < 1024:
            return f"{n} B"
        if n < 1024 * 1024:
            return f"{n / 1024:.1f} KB"
        return f"{n / (1024 * 1024):.1f} MB"

    def _fill(self, widget, side: dict, other: dict, label: str):
        widget.configure(state="normal")
        widget.delete("1.0", "end")
        latest = self._fmt_mtime(side["latest_mtime"])
        other_latest = self._fmt_mtime(other["latest_mtime"])
        widget.insert("end", f"Last modified: {latest}\n", "bold")
        if side["latest_mtime"] and other["latest_mtime"]:
            diff = abs(side["latest_mtime"] - other["latest_mtime"])
            if side["latest_mtime"] > other["latest_mtime"]:
                widget.insert("end", f"  → newer than {label} by {self._fmt_duration(diff)}\n", "newer")
            elif side["latest_mtime"] < other["latest_mtime"]:
                widget.insert("end", f"  → older than {label} by {self._fmt_duration(diff)}\n", "older")
        widget.insert("end", f"Files: {side['file_count']}  ({self._fmt_size(side['total_size'])})\n\n")
        for f in side["files"][:50]:
            widget.insert("end", f"  {f}\n")
        if len(side["files"]) > 50:
            widget.insert("end", f"  … and {len(side['files']) - 50} more\n")
        widget.configure(state="disabled")

    @staticmethod
    def _fmt_duration(seconds: float) -> str:
        if seconds < 60:
            return f"{int(seconds)}s"
        if seconds < 3600:
            return f"{int(seconds // 60)}min"
        if seconds < 86400:
            return f"{int(seconds // 3600)}h"
        return f"{int(seconds // 86400)}d"

    def _refresh(self):
        key = self._sel_var.get()
        d = self.divergences.get(key)
        if not d:
            return
        for w, tag, fg in ((self._local_text, "bold", None),):
            w.tag_config("bold", font=("Consolas", 9, "bold"))
            w.tag_config("newer", foreground="#228833")
            w.tag_config("older", foreground="#cc8800")
        self._remote_text.tag_config("bold", font=("Consolas", 9, "bold"))
        self._remote_text.tag_config("newer", foreground="#228833")
        self._remote_text.tag_config("older", foreground="#cc8800")
        self._fill(self._local_text, d["local"], d["remote"], "cloud")
        self._fill(self._remote_text, d["remote"], d["local"], "local")
        self._local_frame.config(text=f"💻 This PC (local) — {key}")
        self._remote_frame.config(text=f"☁ Cloud — {key}")

    def _resolve(self, keep: str):
        key = self._sel_var.get()
        self.on_resolve(key, keep)
        self.destroy()


class RemoveDialog(tk.Toplevel):
    """Confirm removing a watched folder, with an option to never suggest
    this path again in future scans (persisted in config ignored_paths)."""

    def __init__(self, master, key: str, path: str, on_confirm):
        super().__init__(master)
        self.title("Remove folder")
        self.resizable(False, False)
        self.transient(master)
        self.on_confirm = on_confirm

        ttk.Label(self, text=f"Stop watching [{key}] ?",
                  font=("TkDefaultFont", 10, "bold")).pack(anchor="w", padx=12, pady=(12, 2))
        ttk.Label(self, text=path, foreground="gray", wraplength=420).pack(
            anchor="w", padx=12, pady=(0, 6))
        ttk.Label(self, text="Files already in the cloud are kept.").pack(
            anchor="w", padx=12, pady=(0, 8))

        self.ignore_var = tk.BooleanVar(value=True)
        ttk.Checkbutton(self, variable=self.ignore_var,
                        text="Don't suggest this folder again in future scans"
                        ).pack(anchor="w", padx=12, pady=(0, 4))
        ttk.Label(self, text="(recommended for online games with native cloud saves "
                             "and false positives)",
                  foreground="gray").pack(anchor="w", padx=24, pady=(0, 10))

        btns = ttk.Frame(self)
        btns.pack(fill="x", padx=12, pady=(0, 12))
        ttk.Button(btns, text="Remove", command=self._confirm).pack(side="left", padx=4)
        ttk.Button(btns, text="Cancel", command=self.destroy).pack(side="right", padx=4)

    def _confirm(self):
        self.on_confirm(self.ignore_var.get())
        self.destroy()


class ToolbarTips:
    """Hover tooltips for the toolbar buttons.

    The pointer is tracked on the whole window rather than with per-button
    <Enter> bindings: Windows delivers no mouse events to disabled widgets,
    so greyed-out buttons would never show their tooltip otherwise."""

    def __init__(self, window: tk.Misc, delay_ms: int = 500):
        self.window = window
        self.delay_ms = delay_ms
        self._texts: dict[tk.Misc, str] = {}
        self._tip: tk.Toplevel | None = None
        self._after_id: str | None = None
        self._hover: tk.Misc | None = None
        window.bind("<Motion>", self._on_motion, add="+")
        window.bind("<Leave>", lambda _e: self.hide(), add="+")
        window.bind("<Button-1>", lambda _e: self.hide(), add="+")
        window.bind("<FocusOut>", lambda _e: self.hide(), add="+")

    def register(self, widget: tk.Misc, text: str) -> None:
        self._texts[widget] = text

    def _on_motion(self, event: tk.Event) -> None:
        widget = self.window.winfo_containing(event.x_root, event.y_root)
        if widget is self._hover:
            return
        self.hide()
        self._hover = widget
        text = self._texts.get(widget)
        if text:
            self._after_id = self.window.after(
                self.delay_ms, lambda: self._show(widget, text))

    def _show(self, widget: tk.Misc, text: str) -> None:
        self._after_id = None
        if self._hover is not widget or self._tip is not None:
            return
        try:
            x = widget.winfo_rootx()
            y = widget.winfo_rooty() + widget.winfo_height() + 2
        except tk.TclError:
            return
        tip = tk.Toplevel(self.window)
        tip.wm_overrideredirect(True)
        try:
            tip.wm_attributes("-topmost", True)  # stay above the main window
        except tk.TclError:
            pass
        tk.Label(tip, text=text, justify="left", background="#ffffe0",
                 relief="solid", borderwidth=1, padx=6, pady=3,
                 wraplength=380).pack()
        tip.wm_geometry(f"+{x}+{y}")
        self._tip = tip

    def hide(self) -> None:
        if self._after_id is not None:
            try:
                self.window.after_cancel(self._after_id)
            except tk.TclError:
                pass
            self._after_id = None
        self._hover = None
        if self._tip is not None:
            try:
                self._tip.destroy()
            except tk.TclError:
                pass
            self._tip = None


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
        self.after(1500, self._refresh_quota_bg)

    def _refresh_quota_bg(self):
        """Populate the quota cache so the status bar can show storage usage.
        Runs on its own daemon thread: must not block _run_bg operations."""
        def run():
            try:
                core.check_quota(core.load_config(), log=lambda m: None)
            except Exception:
                pass
            try:
                self.after(0, self._set_status)
            except tk.TclError:
                pass
        threading.Thread(target=run, daemon=True).start()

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
        self._build_menubar()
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

        self._setup_toolbar_style()
        self.tips = ToolbarTips(self)
        self.btn = {}
        # quick-access toolbar: the most frequent actions stay one click away,
        # everything else lives in the menu bar
        toolbar = ttk.Frame(self)
        toolbar.pack(fill="x", padx=6, pady=(2, 0))
        for key, label, tip, cmd in [
            ("sync", "🔄 Sync now",
             "Run a two-way sync now (pull + push) — F5", self.do_sync),
            ("watch_start", "▶ Auto-sync",
             "Start auto-sync: watch the save folders + periodic sync",
             self.do_start_watch),
            ("watch_stop", "⏹ Stop",
             "Stop auto-sync (watching + periodic sync)", self.do_stop_watch),
        ]:
            b = ttk.Button(toolbar, text=label, command=cmd, style="Tool.TButton")
            b.pack(side="left", padx=2)
            self.btn[key] = b
            self.tips.register(b, tip)

        paned = ttk.PanedWindow(self, orient="vertical")
        paned.pack(fill="both", expand=True, padx=6, pady=4)

        top = ttk.LabelFrame(paned, text="📁 Watched folders")
        paned.add(top, weight=3)
        cols = ("key", "path", "state")
        self.tree = ttk.Treeview(top, columns=cols, show="headings", selectmode="browse")
        for c, w in (("key", 200), ("path", 560), ("state", 90)):
            self.tree.heading(c, text=c.capitalize())
            self.tree.column(c, width=w)
        yscroll = ttk.Scrollbar(top, command=self.tree.yview)
        self.tree.configure(yscrollcommand=yscroll.set)
        self.tree.pack(side="left", fill="both", expand=True, padx=(4, 0), pady=4)
        yscroll.pack(side="right", fill="y", padx=(0, 4), pady=4)
        self.tree.bind("<<TreeviewSelect>>", lambda _e: self._update_button_states())
        # right-click context menu on a folder row (on macOS right-click is Button-2)
        self.tree.bind("<Button-3>", self._show_folder_menu)
        if core.system() == "Darwin":
            self.tree.bind("<Button-2>", self._show_folder_menu)

        bottom = ttk.LabelFrame(paned, text="📜 Log")
        paned.add(bottom, weight=2)
        self.log_text = scrolledtext.ScrolledText(bottom, height=12, state="disabled",
                                                  wrap="word", font=("Consolas", 9))
        self.log_text.pack(fill="both", expand=True, padx=4, pady=4)
        self.log_text.tag_config("error", foreground="#cc3333")
        self.log_text.tag_config("warn", foreground="#cc8800")
        self.log_text.tag_config("ok", foreground="#228833")

        self.status = ttk.Label(self, text="", anchor="w", relief="sunken")
        self.status.pack(fill="x", padx=6, pady=(2, 6))

        self._update_button_states()

    def _build_menubar(self):
        """Classic native menu bar: in-window on Windows/Linux (Alt mnemonics),
        in the system menu bar on macOS. Plain-text labels, standard look."""
        mac = core.system() == "Darwin"
        if mac:
            try:
                self.tk.call("tk", "appname", "Nuage")  # system menu shows "Nuage"
            except tk.TclError:
                pass

        menubar = tk.Menu(self)
        self.file_menu = tk.Menu(menubar, tearoff=False)
        self.edit_menu = tk.Menu(menubar, tearoff=False)
        self.tools_menu = tk.Menu(menubar, tearoff=False)
        help_menu = tk.Menu(menubar, tearoff=False)

        self.file_menu.add_command(label="Add folder…", accelerator="Ctrl+N",
                                   command=self.do_add)
        self.file_menu.add_command(label="Remove folder…", accelerator="Del",
                                   command=self.do_remove)
        self._idx_remove = self.file_menu.index("end")
        self.file_menu.add_separator()
        self.file_menu.add_command(label="Settings…", command=self.open_settings)
        self.file_menu.add_separator()
        self.file_menu.add_command(label="Exit", accelerator="⌘Q" if mac else "Ctrl+Q",
                                   command=self._quit)
        menubar.add_cascade(label="File", menu=self.file_menu, underline=0)

        self.edit_menu.add_command(label="Rename…", accelerator="F2",
                                   command=self.do_rename)
        self._idx_rename = self.edit_menu.index("end")
        self.edit_menu.add_command(label="Game exe…", command=self.do_game_exe)
        self.edit_menu.add_command(label="Clean watched list…", command=self.do_clean)
        menubar.add_cascade(label="Edit", menu=self.edit_menu, underline=0)

        self.tools_menu.add_command(label="Scan for saves…", command=self.do_scan)
        self.tools_menu.add_command(label="Sync now", accelerator="F5",
                                    command=self.do_sync)
        self.tools_menu.add_command(label="Status (dry-run)", command=self.do_status)
        self.tools_menu.add_command(label="Conflicts…", command=self.do_conflicts)
        self.tools_menu.add_separator()
        self._auto_var = tk.BooleanVar(value=False)
        self.tools_menu.add_checkbutton(label="Auto-sync", variable=self._auto_var,
                                        command=self._toggle_auto_from_menu)
        menubar.add_cascade(label="Tools", menu=self.tools_menu, underline=0)

        help_menu.add_command(label="Check for updates…", command=self._check_updates_bg)
        help_menu.add_command(label="About Nuage", command=self.open_about)
        menubar.add_cascade(label="Help", menu=help_menu, underline=0)

        self.config(menu=menubar)

        # keyboard accelerators — main window only (dialogs are separate toplevels)
        self.bind("<Control-n>", lambda _e: self.do_add())
        self.bind("<Delete>", lambda _e: self.do_remove())
        self.bind("<F2>", lambda _e: self.do_rename())
        self.bind("<F5>", lambda _e: self.do_sync())
        self.bind("<Command-q>" if mac else "<Control-q>", lambda _e: self._quit())

    def _toggle_auto_from_menu(self):
        if self._auto_var.get():
            self.do_start_watch()
        else:
            self.do_stop_watch()

    def _setup_toolbar_style(self):
        """Roomier toolbar buttons: default font +2 pt and more padding,
        so the emoji icons are big enough to read at a glance."""
        default = tkfont.nametofont("TkDefaultFont")
        size = int(default.cget("size"))
        size = size - 2 if size < 0 else size + 2  # negative sizes are pixels
        self._tool_font = tkfont.Font(family=default.cget("family"), size=size)
        ttk.Style(self).configure("Tool.TButton", font=self._tool_font, padding=(10, 5))

    def _update_button_states(self):
        """Grey out selection-dependent actions (menu entries + buttons) and
        keep the auto-sync controls in sync with the watcher state."""
        sel_state = "normal" if self.tree.selection() else "disabled"
        self.file_menu.entryconfig(self._idx_remove, state=sel_state)
        self.edit_menu.entryconfig(self._idx_rename, state=sel_state)
        watching = bool(self.watcher and self.watcher.is_alive())
        self.btn["watch_start"].configure(state="disabled" if watching else "normal")
        self.btn["watch_stop"].configure(state="normal" if watching else "disabled")
        self._auto_var.set(watching)

    def _show_folder_menu(self, event):
        """Right-click on a watched-folder row: select that row and pop up a
        context menu with the actions that apply to it."""
        item = self.tree.identify_row(event.y)
        if not item:
            return  # right-click on empty space: no menu
        self.tree.selection_set(item)
        self.tree.focus(item)
        self._update_button_states()
        menu = tk.Menu(self, tearoff=False)
        menu.add_command(label="Sync now",
                         command=lambda: self.do_sync_folder(item))
        menu.add_separator()
        menu.add_command(label="Rename…", accelerator="F2", command=self.do_rename)
        menu.add_separator()
        menu.add_command(label="Remove from list…", accelerator="Del",
                         command=self.do_remove)
        try:
            menu.tk_popup(event.x_root, event.y_root)
        finally:
            menu.grab_release()

    def _set_status(self):
        r = self.cfg.get("remote", "?")
        rd = self.cfg.get("remote_dir", "")
        n = len([f for f in self.cfg.get("folders", []) if f.get("path")])
        auto = "auto-sync ON" if (self.watcher and self.watcher.is_alive()) else "auto-sync off"
        mins = max(1, int(self.cfg.get("interval_sec", 300)) // 60)
        quota_txt = ""
        q = core.cached_quota()
        if q and q.get("pct") is not None:
            label = "cloud" if q["source"] == "cloud" else "disk"
            warn = " ⚠" if q["pct"] >= core.QUOTA_WARN_PCT else ""
            quota_txt = (f"   |   {label}: {q['pct']:.0f}% full "
                         f"({core.fmt_bytes(q['used'])}/{core.fmt_bytes(q['total'])}){warn}")
        self.status.config(
            text=f"Cloud: {r}:{rd}   |   engine: {self.cfg.get('engine')}   |   "
                 f"{n} folder(s)   |   {auto} (every {mins} min){quota_txt}   |   "
                 f"config: {core.config_path()}")
        self._update_button_states()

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
                "Restart now to install it? Nuage closes and reopens automatically "
                "(verified restart, up to ~1 minute)."):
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
        cfg = core.load_config()
        new = core.filter_already_watched(found, cfg)
        skipped = len(found) - len(new)
        if skipped:
            self.log(f"{skipped} detected folder(s) already watched — hidden from the list.")
        if not new:
            self.log("Nothing new to add — every detected folder is already watched.", "ok")
            return
        self.log(f"{len(new)} new folder(s) detected.")
        ScanDialog(self, new, on_add=lambda sel: self._add_scanned(sel))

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
        folder = next((f for f in self.cfg.get("folders", []) if f.get("key") == key), None)
        path = folder.get("path", "") if folder else ""

        def confirmed(ignore: bool):
            core.remove_folder(key, ignore=ignore, log=lambda m: self.log(m))
            self.refresh_tree()

        RemoveDialog(self, key, path, on_confirm=confirmed)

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

    def do_sync_folder(self, key: str):
        """Sync a single watched folder (right-click context menu: Sync now)."""
        self.log(f"--- sync [{key}] {time.strftime('%Y-%m-%d %H:%M:%S')} ---")

        def run():
            cfg = core.load_config()
            folder = next((f for f in cfg.get("folders", [])
                           if f.get("key") == key and f.get("path")), None)
            if folder is None:
                self.log(f"ERROR: folder {key} not found", "error")
                return
            core.sync_one(cfg, folder, log=self.log)

        self._run_bg(run, done=self.refresh_tree)

    def do_conflicts(self):
        self.log("Checking for divergent saves (local vs cloud)...")

        def run():
            cfg = core.load_config()
            divs = core.scan_divergences(cfg, log=self.log)
            self.after(0, lambda: self._show_conflicts(divs))

        self._run_bg(run)

    def _show_conflicts(self, divergences: dict[str, dict]):
        if not divergences:
            self.log("No divergence detected — local and cloud are consistent.", "ok")
            return
        self.log(f"⚠ {len(divergences)} folder(s) have diverged saves.", "warn")
        ConflictDialog(self, divergences, on_resolve=self._on_conflict_resolve)

    def _on_conflict_resolve(self, key: str, keep: str):
        self.log(f"Resolving [{key}]: keeping {keep}...")

        def run():
            cfg = core.load_config()
            folder = next((f for f in cfg.get("folders", []) if f.get("key") == key), None)
            if folder is None:
                self.log(f"ERROR: folder {key} not found", "error")
                return
            core.resolve_divergence(cfg, folder, keep, log=self.log)

        self._run_bg(run, done=self.refresh_tree)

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
