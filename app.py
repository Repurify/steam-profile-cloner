"""Profile Clone - copy a Steam profile's name and avatar onto your account.

Uses the Steam client's own web session; no password is ever entered.
"""
from __future__ import annotations

import io
import json
import queue
import sys
import threading
import time
import tkinter as tk
from pathlib import Path
from tkinter import messagebox

import requests
from PIL import Image, ImageDraw, ImageFont, ImageOps, ImageTk

from steam_api import (
    Profile,
    SteamAPIError,
    download_image,
    fetch_profile,
    prepare_avatar,
    set_avatar,
    set_persona_name,
)
from steam_session import SessionError, SessionInfo, discover_session, session_from_cookie_string

APP_DIR = (
    Path(sys.executable).resolve().parent
    if getattr(sys, "frozen", False)
    else Path(__file__).resolve().parent
)
DATA_DIR = APP_DIR / "data"
BACKUP_JSON = DATA_DIR / "backup.json"
BACKUP_AVATAR = DATA_DIR / "backup_avatar.bin"

BG = "#0f141b"
CARD = "#171e28"
FIELD = "#0b1016"
BORDER = "#26313f"
TEXT = "#e8eef4"
MUTED = "#8b9aab"
DIM = "#5b6b7c"
ACCENT = "#66c0f4"
ACCENT_ACTIVE = "#8ed3fb"
ACCENT_DARK = "#1d3a4c"
GREEN = "#6fbf4a"
RED = "#e06c75"
AMBER = "#e5b567"

BODY = ("Segoe UI", 10)
BODY_BOLD = ("Segoe UI Semibold", 10)
SMALL = ("Segoe UI", 9)
MONO = ("Consolas", 9)
TITLE = ("Segoe UI Semibold", 17)
CARD_NAME = ("Segoe UI Semibold", 14)


class CloneError(RuntimeError):
    def __init__(self, message: str, done: list[str]):
        super().__init__(message)
        self.done = done


class App(tk.Tk):
    def __init__(self) -> None:
        super().__init__()
        self.title("Profile Clone")
        self.geometry("1020x760")
        self.minsize(940, 700)
        self.configure(bg=BG)

        DATA_DIR.mkdir(parents=True, exist_ok=True)

        self.session: SessionInfo | None = None
        self.target: Profile | None = None
        self.busy = False
        self._queue: queue.Queue = queue.Queue()
        self._photos: dict[str, ImageTk.PhotoImage] = {}
        self._placeholder_image = self._make_placeholder(96, "?")

        self.copy_name_var = tk.BooleanVar(value=True)
        self.copy_avatar_var = tk.BooleanVar(value=True)
        self.url_var = tk.StringVar()

        self._build()
        self.after(80, self._drain)
        self.after(150, self._start_session_load)

    # ------------------------------------------------------------------ layout
    def _build(self) -> None:
        header = tk.Frame(self, bg=BG)
        header.pack(fill="x", padx=24, pady=(20, 6))

        title_box = tk.Frame(header, bg=BG)
        title_box.pack(side="left")
        tk.Label(title_box, text="PROFILE CLONE", bg=BG, fg=TEXT, font=TITLE).pack(anchor="w")
        tk.Label(
            title_box,
            text="Mirror a Steam profile's name and picture onto the signed-in account",
            bg=BG,
            fg=MUTED,
            font=SMALL,
        ).pack(anchor="w", pady=(2, 0))

        pill = tk.Frame(header, bg=CARD, highlightbackground=BORDER, highlightthickness=1)
        pill.pack(side="right", pady=6, ipadx=10, ipady=5)
        self.status_dot = tk.Canvas(pill, width=10, height=10, bg=CARD, highlightthickness=0)
        self.status_dot.pack(side="left", padx=(2, 7))
        self.status_dot_id = self.status_dot.create_oval(2, 2, 9, 9, fill=DIM, outline="")
        self.status_label = tk.Label(pill, text="connecting…", bg=CARD, fg=MUTED, font=SMALL)
        self.status_label.pack(side="left", padx=(0, 2))

        body = tk.Frame(self, bg=BG)
        body.pack(fill="both", expand=True, padx=24, pady=(10, 0))

        # ---- target URL row
        url_card = tk.Frame(body, bg=CARD, highlightbackground=BORDER, highlightthickness=1)
        url_card.pack(fill="x")
        inner = tk.Frame(url_card, bg=CARD)
        inner.pack(fill="x", padx=16, pady=13)

        tk.Label(inner, text="TARGET PROFILE URL", bg=CARD, fg=MUTED, font=("Segoe UI Semibold", 8)).pack(anchor="w")
        row = tk.Frame(inner, bg=CARD)
        row.pack(fill="x", pady=(6, 0))

        entry_wrap = tk.Frame(row, bg=FIELD, highlightbackground=BORDER, highlightthickness=1)
        entry_wrap.pack(side="left", fill="x", expand=True)
        self.url_entry = tk.Entry(
            entry_wrap,
            textvariable=self.url_var,
            bg=FIELD,
            fg=TEXT,
            insertbackground=TEXT,
            relief="flat",
            bd=0,
            font=("Segoe UI", 11),
        )
        self.url_entry.pack(fill="x", padx=11, pady=9)
        self.url_entry.bind("<Return>", lambda _event: self.fetch_target())

        self.fetch_button = self._button(row, "FETCH", self.fetch_target, accent=False)
        self.fetch_button.pack(side="left", padx=(10, 0))

        # ---- cards
        cards = tk.Frame(body, bg=BG)
        cards.pack(fill="x", pady=14)
        cards.grid_columnconfigure(0, weight=1, uniform="cards")
        cards.grid_columnconfigure(1, weight=1, uniform="cards")

        self.me_card = self._profile_card(cards, 0, "YOUR ACCOUNT", "Not connected", "—", "Waiting for the Steam client")
        self.target_card = self._profile_card(cards, 1, "TARGET", "No profile loaded", "—", "Paste a profile URL above")

        # ---- options / action
        action = tk.Frame(body, bg=CARD, highlightbackground=BORDER, highlightthickness=1)
        action.pack(fill="x")
        action_inner = tk.Frame(action, bg=CARD)
        action_inner.pack(fill="x", padx=16, pady=14)

        opts = tk.Frame(action_inner, bg=CARD)
        opts.pack(side="left")
        tk.Label(opts, text="WHAT TO COPY", bg=CARD, fg=MUTED, font=("Segoe UI Semibold", 8)).pack(anchor="w")
        checks = tk.Frame(opts, bg=CARD)
        checks.pack(anchor="w", pady=(4, 0))
        self._checkbox(checks, "Name", self.copy_name_var)
        self._checkbox(checks, "Profile picture", self.copy_avatar_var)

        self.clone_button = self._button(action_inner, "CLONE PROFILE", self.clone_profile, accent=True)
        self.clone_button.pack(side="right", ipadx=18, ipady=4)

        # ---- log
        log_card = tk.Frame(body, bg=CARD, highlightbackground=BORDER, highlightthickness=1)
        log_card.pack(fill="both", expand=True, pady=(14, 0))
        log_head = tk.Frame(log_card, bg=CARD)
        log_head.pack(fill="x", padx=16, pady=(11, 0))
        tk.Label(log_head, text="ACTIVITY", bg=CARD, fg=MUTED, font=("Segoe UI Semibold", 8)).pack(side="left")
        self.clear_log = tk.Label(log_head, text="clear", bg=CARD, fg=DIM, font=SMALL, cursor="hand2")
        self.clear_log.pack(side="right")
        self.clear_log.bind("<Button-1>", lambda _e: self._clear_log())

        self.log = tk.Text(
            log_card,
            height=6,
            bg=CARD,
            fg=MUTED,
            insertbackground=TEXT,
            relief="flat",
            bd=0,
            font=MONO,
            wrap="word",
            state="disabled",
            padx=16,
            pady=8,
        )
        self.log.pack(fill="both", expand=True, pady=(4, 8))
        self.log.tag_configure("ok", foreground=GREEN)
        self.log.tag_configure("err", foreground=RED)
        self.log.tag_configure("warn", foreground=AMBER)
        self.log.tag_configure("time", foreground=DIM)

        # ---- footer
        footer = tk.Frame(self, bg=BG)
        footer.pack(fill="x", padx=24, pady=(10, 14))

        self.source_label = tk.Label(footer, text="Session: not connected", bg=BG, fg=DIM, font=SMALL)
        self.source_label.pack(side="left")

        self.restore_button = self._text_button(footer, "Restore last profile", self.restore_profile)
        self.restore_button.pack(side="right", padx=(14, 0))
        self.cookie_button = self._text_button(footer, "Paste cookies", self.cookie_dialog)
        self.cookie_button.pack(side="right", padx=(14, 0))
        self.refresh_button = self._text_button(footer, "Refresh session", self.refresh_session)
        self.refresh_button.pack(side="right")

        self._update_restore_state()
        self._log("Ready. Waiting for the Steam session…")

    def _profile_card(self, parent, column: int, heading: str, name: str, sid: str, status: str) -> dict:
        card = tk.Frame(parent, bg=CARD, highlightbackground=BORDER, highlightthickness=1)
        card.grid(row=0, column=column, sticky="nsew", padx=(0, 7) if column == 0 else (7, 0))
        inner = tk.Frame(card, bg=CARD)
        inner.pack(fill="both", expand=True, padx=16, pady=14)

        tk.Label(inner, text=heading, bg=CARD, fg=MUTED, font=("Segoe UI Semibold", 8)).pack(anchor="w")

        row = tk.Frame(inner, bg=CARD)
        row.pack(fill="x", pady=(10, 0))

        avatar = tk.Label(row, bg=CARD, image=self._placeholder_image)
        avatar.pack(side="left")

        text_box = tk.Frame(row, bg=CARD)
        text_box.pack(side="left", fill="x", expand=True, padx=(14, 0))

        name_label = tk.Label(
            text_box, text=name, bg=CARD, fg=TEXT, font=CARD_NAME, anchor="w", justify="left", wraplength=300
        )
        name_label.pack(anchor="w", fill="x")
        id_label = tk.Label(text_box, text=sid, bg=CARD, fg=MUTED, font=MONO, anchor="w")
        id_label.pack(anchor="w", pady=(3, 0))

        status_label = tk.Label(
            inner, text=status, bg=CARD, fg=DIM, font=SMALL, anchor="w", justify="left", wraplength=430
        )
        status_label.pack(anchor="w", fill="x", pady=(10, 0))

        return {
            "frame": card,
            "avatar": avatar,
            "name": name_label,
            "id": id_label,
            "status": status_label,
        }

    def _button(self, parent, text: str, command, accent: bool) -> tk.Button:
        return tk.Button(
            parent,
            text=text,
            command=command,
            bg=ACCENT if accent else ACCENT_DARK,
            fg="#08121a" if accent else TEXT,
            activebackground=ACCENT_ACTIVE if accent else "#254a60",
            activeforeground="#08121a" if accent else TEXT,
            relief="flat",
            bd=0,
            font=BODY_BOLD,
            padx=16,
            pady=9,
            cursor="hand2",
            disabledforeground="#6b7a89",
        )

    def _text_button(self, parent, text: str, command) -> tk.Label:
        label = tk.Label(parent, text=text, bg=BG, fg=ACCENT, font=SMALL, cursor="hand2")
        label.bind("<Button-1>", lambda _e: command())
        label.bind("<Enter>", lambda _e: label.configure(fg=ACCENT_ACTIVE))
        label.bind("<Leave>", lambda _e: label.configure(fg=ACCENT))
        return label

    def _checkbox(self, parent, text: str, variable: tk.BooleanVar) -> None:
        tk.Checkbutton(
            parent,
            text=text,
            variable=variable,
            bg=CARD,
            fg=TEXT,
            activebackground=CARD,
            activeforeground=TEXT,
            selectcolor=FIELD,
            highlightthickness=0,
            bd=0,
            font=BODY,
            cursor="hand2",
            padx=0,
        ).pack(side="left", padx=(0, 16))

    # ------------------------------------------------------------------ images
    def _make_placeholder(self, size: int, letter: str) -> ImageTk.PhotoImage:
        image = Image.new("RGB", (size, size), CARD)
        draw = ImageDraw.Draw(image)
        draw.ellipse((0, 0, size - 1, size - 1), fill="#1e2835", outline="#33414f", width=2)
        try:
            font = ImageFont.truetype("segoeui.ttf", int(size * 0.38))
        except OSError:
            font = ImageFont.load_default()
        box = draw.textbbox((0, 0), letter, font=font)
        draw.text(
            ((size - (box[2] - box[0])) / 2 - box[0], (size - (box[3] - box[1])) / 2 - box[1]),
            letter,
            font=font,
            fill="#5b6b7c",
        )
        return ImageTk.PhotoImage(image)

    def _circle_photo(self, raw: bytes, size: int = 96) -> ImageTk.PhotoImage:
        image = Image.open(io.BytesIO(raw)).convert("RGB")
        image = ImageOps.fit(image, (size, size), Image.LANCZOS)
        mask = Image.new("L", (size * 4, size * 4), 0)
        ImageDraw.Draw(mask).ellipse((0, 0, size * 4 - 1, size * 4 - 1), fill=255)
        mask = mask.resize((size, size), Image.LANCZOS)
        result = Image.new("RGBA", (size, size), (0, 0, 0, 0))
        result.paste(image, (0, 0), mask)
        return ImageTk.PhotoImage(result)

    def _load_avatar(self, key: str, label: tk.Label, url: str) -> None:
        if not url:
            return

        def work() -> bytes | None:
            http = self.session.http if self.session else requests
            response = http.get(url, timeout=20)
            return response.content if response.status_code == 200 else None

        def done(raw: bytes | None) -> None:
            if not raw:
                return
            try:
                photo = self._circle_photo(raw)
            except Exception:
                return
            self._photos[key] = photo
            label.configure(image=photo)

        self._run(work, done, lambda _exc: None, quiet=True)

    # ------------------------------------------------------------------ session
    def _start_session_load(self) -> None:
        self._set_status("connecting…", DIM)
        self._run(discover_session, self._session_ok, self._session_fail)

    def refresh_session(self) -> None:
        if self.busy:
            return
        self._set_busy(True, "Re-reading the Steam client session…")
        self._run(discover_session, self._session_ok, self._session_fail)

    def _session_ok(self, info: SessionInfo) -> None:
        self.session = info
        self._set_busy(False)
        self._set_status("connected", GREEN)
        self.source_label.configure(text=f"Session: {info.source}")
        self.me_card["name"].configure(text=info.name)
        self.me_card["id"].configure(text=info.steamid)
        self.me_card["status"].configure(
            text=f"Signed in via {info.source} · {info.profile_url}", fg=MUTED
        )
        self._load_avatar("me", self.me_card["avatar"], info.avatar)
        self._log(f"Connected as {info.name} ({info.steamid}) — {info.source}", "ok")

        if self.target:
            self.clone_button.configure(state="normal")
        else:
            self.clone_button.configure(state="disabled")

    def _session_fail(self, exc: Exception) -> None:
        self.session = None
        self._set_busy(False)
        self._set_status("not connected", RED)
        self.me_card["name"].configure(text="Not connected")
        self.me_card["id"].configure(text="—")
        self.me_card["avatar"].configure(image=self._placeholder_image)
        self.me_card["status"].configure(text=str(exc).splitlines()[0], fg=RED)
        self.source_label.configure(text="Session: not connected")
        self.clone_button.configure(state="disabled")
        self._log(str(exc), "err")

    # ------------------------------------------------------------------ target
    def fetch_target(self) -> None:
        if self.busy:
            return
        if not self.session:
            self._error("Connect to your Steam account first.")
            return

        text = self.url_var.get().strip()
        if not text:
            self._error("Paste a Steam profile URL first.")
            return

        self._set_busy(True, "Loading the target profile…")
        self._run(
            lambda: fetch_profile(self.session.http, text),
            self._target_ok,
            self._target_fail,
        )

    def _target_ok(self, profile: Profile) -> None:
        self.target = profile
        self._set_busy(False)
        self.target_card["name"].configure(text=profile.name)
        self.target_card["id"].configure(text=profile.steamid)
        self.target_card["status"].configure(text=profile.short_url, fg=MUTED)
        self._load_avatar("target", self.target_card["avatar"], profile.avatar)
        self._log(f"Target loaded: {profile.name} ({profile.steamid})", "ok")
        if self.session:
            self.clone_button.configure(state="normal")

    def _target_fail(self, exc: Exception) -> None:
        self.target = None
        self._set_busy(False)
        self.clone_button.configure(state="disabled")
        self.target_card["name"].configure(text="No profile loaded")
        self.target_card["id"].configure(text="—")
        self.target_card["status"].configure(text="Paste a profile URL above", fg=DIM)
        self._error(str(exc))

    # ------------------------------------------------------------------ clone
    def clone_profile(self) -> None:
        if self.busy:
            return
        if not self.session:
            self._error("Connect to your Steam account first.")
            return
        if not self.target:
            self._error("Load a target profile first.")
            return

        copy_name = self.copy_name_var.get()
        copy_avatar = self.copy_avatar_var.get()
        if not copy_name and not copy_avatar:
            self._error("Tick at least one thing to copy.")
            return

        parts = []
        if copy_name:
            parts.append(f'name  →  "{self.target.name}"')
        if copy_avatar:
            parts.append("picture  →  copied from the target")
        if not messagebox.askyesno(
            "Clone profile",
            "Change your Steam profile?\n\n"
            f"From: {self.session.name}\n"
            f"To:   {self.target.name}\n\n"
            + "\n".join(parts),
            parent=self,
        ):
            return

        session = self.session
        target = self.target
        self._set_busy(True, "Cloning profile…")
        self._log(f"Cloning {target.name}…")

        def work():
            done: list[str] = []
            try:
                self._save_backup(session)
                if copy_name:
                    set_persona_name(
                        session.http, session.steamid, session.sessionid, target.name
                    )
                    done.append("name")
                    self._queue.put(("ok", lambda _r: self._log("Name updated.", "ok"), None, False))
                if copy_avatar:
                    raw = download_image(session.http, target.avatar)
                    data, filename, content_type = prepare_avatar(raw)
                    set_avatar(
                        session.http,
                        session.steamid,
                        session.sessionid,
                        data,
                        filename,
                        content_type,
                    )
                    done.append("avatar")
                    self._queue.put(("ok", lambda _r: self._log("Profile picture updated.", "ok"), None, False))
                time.sleep(1.4)
                fresh = fetch_profile(session.http, session.steamid)
                return done, fresh
            except Exception as exc:
                raise CloneError(str(exc), done) from exc

        self._run(work, self._clone_ok, self._clone_fail)

    def _clone_ok(self, result) -> None:
        done, fresh = result
        self._set_busy(False)
        if self.session:
            self.session.name = fresh.name
            self.session.avatar = fresh.avatar
        self.me_card["name"].configure(text=fresh.name)
        self.me_card["id"].configure(text=fresh.steamid)
        self._load_avatar("me", self.me_card["avatar"], fresh.avatar)
        self._update_restore_state()
        self._log("Done. Profile now matches the target.", "ok")
        messagebox.showinfo(
            "Done",
            f"Profile updated.\n\nName: {fresh.name}\nChanged: {', '.join(done)}",
            parent=self,
        )

    def _clone_fail(self, exc: Exception) -> None:
        self._set_busy(False)
        done = getattr(exc, "done", [])
        if done:
            self._log(f"Partial success ({', '.join(done)}), then: {exc}", "err")
            self._error(
                f"Only part of the clone worked.\n\nApplied: {', '.join(done)}\n\n{exc}"
            )
        else:
            self._log(f"Clone failed: {exc}", "err")
            self._error(str(exc))

    # ------------------------------------------------------------------ backup
    def _save_backup(self, session: SessionInfo) -> None:
        payload = {
            "steamid": session.steamid,
            "name": session.name,
            "avatar": session.avatar,
            "saved_at": time.time(),
            "has_avatar_file": False,
        }
        try:
            raw = download_image(session.http, session.avatar)
            data, filename, content_type = prepare_avatar(raw)
            BACKUP_AVATAR.write_bytes(data)
            payload["avatar_filename"] = filename
            payload["avatar_content_type"] = content_type
            payload["has_avatar_file"] = True
        except Exception:
            pass
        BACKUP_JSON.write_text(json.dumps(payload, indent=2), encoding="utf-8")

    def _update_restore_state(self) -> None:
        exists = BACKUP_JSON.exists()
        self.restore_button.configure(fg=ACCENT if exists else DIM, cursor="hand2" if exists else "arrow")

    def restore_profile(self) -> None:
        if self.busy:
            return
        if not self.session:
            self._error("Connect to your Steam account first.")
            return
        if not BACKUP_JSON.exists():
            self._error("There is no saved profile to restore yet.")
            return

        try:
            backup = json.loads(BACKUP_JSON.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            self._error("The saved profile backup is unreadable.")
            return

        if not messagebox.askyesno(
            "Restore profile",
            f'Restore your previous profile?\n\nName: {backup.get("name", "?")}',
            parent=self,
        ):
            return

        session = self.session
        self._set_busy(True, "Restoring your profile…")

        def work():
            set_persona_name(
                session.http, session.steamid, session.sessionid, backup["name"]
            )
            if BACKUP_AVATAR.exists():
                raw = BACKUP_AVATAR.read_bytes()
                filename = backup.get("avatar_filename", "avatar.jpg")
                content_type = backup.get("avatar_content_type", "image/jpeg")
                set_avatar(
                    session.http,
                    session.steamid,
                    session.sessionid,
                    raw,
                    filename,
                    content_type,
                )
            time.sleep(1.2)
            return fetch_profile(session.http, session.steamid)

        self._run(work, self._restore_ok, self._clone_fail)

    def _restore_ok(self, profile: Profile) -> None:
        self._set_busy(False)
        if self.session:
            self.session.name = profile.name
            self.session.avatar = profile.avatar
        self.me_card["name"].configure(text=profile.name)
        self._load_avatar("me", self.me_card["avatar"], profile.avatar)
        self._log(f"Restored previous profile ({profile.name}).", "ok")
        messagebox.showinfo("Restored", f"Your profile name is back to {profile.name}.", parent=self)

    # ------------------------------------------------------------------ manual cookies
    def cookie_dialog(self) -> None:
        window = tk.Toplevel(self)
        window.title("Connect with a cookie")
        window.configure(bg=BG)
        window.geometry("680x500")
        window.transient(self)
        window.grab_set()

        tk.Label(window, text="PASTE A STEAM COMMUNITY COOKIE", bg=BG, fg=TEXT, font=BODY_BOLD).pack(
            anchor="w", padx=20, pady=(18, 4)
        )
        instructions = (
            "Use this only if the Steam client session cannot be read.\n\n"
            "1. Open steamcommunity.com in your browser and sign in.\n"
            "2. Press F12 → Application → Cookies → steamcommunity.com.\n"
            "3. Copy the value of steamLoginSecure (and sessionid if present).\n"
            "4. Paste it below as: steamLoginSecure=...; sessionid=..."
        )
        tk.Label(
            window, text=instructions, bg=BG, fg=MUTED, font=SMALL, justify="left", anchor="w"
        ).pack(fill="x", padx=20)

        text = tk.Text(
            window,
            height=8,
            bg=FIELD,
            fg=TEXT,
            insertbackground=TEXT,
            relief="flat",
            font=MONO,
            wrap="word",
            padx=10,
            pady=8,
            highlightbackground=BORDER,
            highlightthickness=1,
        )
        text.pack(fill="both", expand=True, padx=20, pady=14)

        row = tk.Frame(window, bg=BG)
        row.pack(fill="x", padx=20, pady=(0, 18))
        tk.Button(
            row,
            text="CANCEL",
            command=window.destroy,
            bg=CARD,
            fg=TEXT,
            relief="flat",
            bd=0,
            font=BODY_BOLD,
            padx=16,
            pady=9,
            cursor="hand2",
        ).pack(side="right")
        use = tk.Button(
            row,
            text="USE THIS SESSION",
            command=lambda: self._use_cookie(window, text.get("1.0", "end")),
            bg=ACCENT,
            fg="#08121a",
            activebackground=ACCENT_ACTIVE,
            relief="flat",
            bd=0,
            font=BODY_BOLD,
            padx=16,
            pady=9,
            cursor="hand2",
        )
        use.pack(side="right", padx=(0, 10))

    def _use_cookie(self, window: tk.Toplevel, value: str) -> None:
        window.destroy()
        self._set_busy(True, "Checking the pasted session…")
        self._run(lambda: session_from_cookie_string(value), self._session_ok, self._session_fail)

    # ------------------------------------------------------------------ helpers
    def _run(self, work, on_ok=None, on_err=None, quiet: bool = False) -> None:
        def runner():
            try:
                result = work()
            except Exception as exc:
                self._queue.put(("err", on_err, exc, quiet))
            else:
                self._queue.put(("ok", on_ok, result, False))

        threading.Thread(target=runner, daemon=True).start()

    def _drain(self) -> None:
        try:
            while True:
                kind, callback, payload, quiet = self._queue.get_nowait()
                if kind == "ok":
                    if callback:
                        callback(payload)
                else:
                    if callback:
                        callback(payload)
                    elif not quiet:
                        self._error(str(payload))
        except queue.Empty:
            pass
        self.after(80, self._drain)

    def _set_busy(self, busy: bool, message: str | None = None) -> None:
        self.busy = busy
        state = "disabled" if busy else "normal"
        self.fetch_button.configure(state=state)
        self.clone_button.configure(
            state="normal" if (not busy and self.session and self.target) else "disabled"
        )
        if busy:
            self._set_status(message or "working…", ACCENT)
        elif self.session:
            self._set_status("connected", GREEN)

    def _set_status(self, text: str, color: str) -> None:
        self.status_label.configure(text=text, fg=color if color != DIM else MUTED)
        self.status_dot.itemconfigure(self.status_dot_id, fill=color)

    def _log(self, message: str, tag: str | None = None) -> None:
        self.log.configure(state="normal")
        self.log.insert("end", time.strftime("%H:%M:%S  "), "time")
        self.log.insert("end", message + "\n", tag)
        self.log.configure(state="disabled")
        self.log.see("end")

    def _clear_log(self) -> None:
        self.log.configure(state="normal")
        self.log.delete("1.0", "end")
        self.log.configure(state="disabled")

    def _error(self, message: str) -> None:
        self._log(message.splitlines()[0], "err")
        messagebox.showerror("Profile Clone", message, parent=self)


def cli_check() -> int:
    from steam_api import fetch_profile as fetch

    try:
        info = discover_session()
    except SessionError as exc:
        print("SESSION FAILED")
        print(exc)
        return 1

    print(f"SESSION OK  {info.steamid}  {info.name}  [{info.source}]")
    for argument in sys.argv[2:]:
        try:
            profile = fetch(info.http, argument)
        except SteamAPIError as exc:
            print(f"TARGET FAILED  {argument}: {exc}")
            continue
        print(f"TARGET OK  {profile.steamid}  {profile.name}  {profile.avatar}")
    return 0


def main() -> int:
    if "--check" in sys.argv:
        return cli_check()
    app = App()
    app.mainloop()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
