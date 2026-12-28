#!/usr/bin/env python3
"""ForgeOS Native Ambient Overlay (GTK3 + Cairo over authenticated UDS IPC).

Connects directly to the local ForgeOS Unix domain socket (`service.sock`) using
`service.token` (0600) — no browser or HTTP bridge required. Single-instance via
Gtk.Application so waking ForgeOS raises the existing overlay cleanly.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import socket
import sys
import time
import uuid
from pathlib import Path
from typing import Any

import gi

gi.require_version("Gtk", "3.0")
gi.require_version("Gdk", "3.0")
from gi.repository import Gdk, Gio, GLib, Gtk  # noqa: E402

IPC_PROTOCOL_VERSION = 1

STATE_COLORS = {
    "idle": "#94A3B8",
    "wake_detected": "#0EA5FF",
    "listening": "#0EA5FF",
    "transcribing": "#0EA5FF",
    "planning": "#6366F1",
    "verifying": "#6366F1",
    "executing": "#0EA5FF",
    "awaiting_approval": "#F59E0B",
    "speaking": "#0EA5FF",
    "complete": "#10B981",
    "error": "#EF4444",
    "cancelled": "#F59E0B",
}

CSS = b"""
window.overlay-win {
    background-color: #0B1020;
    color: #F8FAFC;
    border-radius: 16px;
    border: 1px solid #1F2937;
}
.overlay-card {
    background-color: #111827;
    border-radius: 16px;
    border: 1.5px solid #0EA5FF;
    padding: 12px 14px;
}
.orb-box {
    background-color: #0B1020;
    border-radius: 24px;
    border: 2px solid #0EA5FF;
    min-width: 46px;
    min-height: 46px;
}
.orb-box.state-idle { border-color: #94A3B8; }
.orb-box.state-planning, .orb-box.state-verifying { border-color: #6366F1; }
.orb-box.state-awaiting_approval, .orb-box.state-cancelled { border-color: #F59E0B; }
.orb-box.state-complete { border-color: #10B981; }
.orb-box.state-error { border-color: #EF4444; }
.orb-glyph {
    font-weight: 800;
    font-size: 12px;
    color: #F8FAFC;
}
.wave-bar {
    background-color: #0EA5FF;
    border-radius: 2px;
}
.wave-bar.indigo {
    background-color: #6366F1;
}
.state-chip {
    font-weight: 700;
    font-size: 12px;
    color: #0EA5FF;
}
.mic-label {
    font-size: 11px;
    color: #94A3B8;
}
.detail-label {
    font-size: 12px;
    color: #E2E8F0;
}
.approval-box {
    background-color: rgba(245, 158, 11, 0.14);
    border: 1px solid #F59E0B;
    border-radius: 10px;
    padding: 8px 10px;
}
button.btn-primary {
    background: #0EA5FF;
    color: #04111D;
    font-weight: 700;
    border-radius: 8px;
    border: none;
    padding: 5px 11px;
}
button.btn-secondary {
    background: #0B1020;
    color: #F8FAFC;
    border-radius: 8px;
    border: 1px solid #1F2937;
    padding: 5px 11px;
}
button.btn-danger {
    background: rgba(239, 68, 68, 0.22);
    color: #FCA5A5;
    border-radius: 8px;
    border: 1px solid #EF4444;
    padding: 5px 11px;
}
button.btn-success {
    background: rgba(16, 185, 129, 0.22);
    color: #6EE7B7;
    border-radius: 8px;
    border: 1px solid #10B981;
    padding: 5px 11px;
}
entry.task-entry {
    background: #0B1020;
    color: #F8FAFC;
    border: 1px solid #1F2937;
    border-radius: 8px;
    padding: 6px 8px;
}
"""


def forgeos_data_dir() -> Path:
    xdg = os.environ.get("XDG_DATA_HOME", "").strip()
    if xdg:
        return Path(xdg) / "forgeos"
    return Path.home() / ".local" / "share" / "forgeos"


def ipc_call(kind: str, payload: dict[str, Any] | None = None) -> dict[str, Any]:
    data_dir = forgeos_data_dir()
    sock_path = data_dir / "service.sock"
    token_path = data_dir / "service.token"
    if not sock_path.exists() or not token_path.exists():
        raise RuntimeError("ForgeOS service is not running")
    token = token_path.read_text(encoding="utf-8").strip()
    req = {
        "protocol_version": IPC_PROTOCOL_VERSION,
        "request_id": f"ovl-{uuid.uuid4().hex[:10]}",
        "auth_token": token,
        "kind": kind,
        "payload": payload or {},
    }
    raw = (json.dumps(req) + "\n").encode("utf-8")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(2.0)
        s.connect(str(sock_path))
        s.sendall(raw)
        chunks = []
        while True:
            chunk = s.recv(65536)
            if not chunk:
                break
            chunks.append(chunk)
            if b"\n" in chunk:
                break
    resp = json.loads(b"".join(chunks).decode("utf-8").splitlines()[0])
    if not resp.get("ok"):
        raise RuntimeError(resp.get("error") or "IPC error")
    return resp.get("data") or {}


def hex_to_rgb(h: str) -> tuple[float, float, float]:
    h = h.lstrip("#")
    return tuple(int(h[i : i + 2], 16) / 255.0 for i in (0, 2, 4))


class AmbientOverlayWindow(Gtk.ApplicationWindow):
    def __init__(self, app: Gtk.Application, auto_hide: bool) -> None:
        super().__init__(application=app, title="ForgeOS Ambient Overlay")
        self.auto_hide = auto_hide
        self.current_state = "wake_detected"
        self.phase = 0.0
        self.idle_since: float | None = None
        self.last_transcript: str | None = None
        self.active_approval_task_id: str | None = None
        self.active_cancel_task_id: str | None = None
        self.voice_muted = False

        self.get_style_context().add_class("overlay-win")
        self.set_decorated(False)
        self.set_resizable(False)
        self.set_keep_above(True)
        self.set_skip_taskbar_hint(True)
        self.set_default_size(430, 120)

        # Position near top-center on X11 (Wayland compositors manage placement).
        if not os.environ.get("WAYLAND_DISPLAY"):
            display = Gdk.Display.get_default()
            monitor = display.get_primary_monitor() if display else None
            if monitor is not None:
                geo = monitor.get_geometry()
                self.move(geo.x + max(20, (geo.width - 430) // 2), geo.y + 44)

        root = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=10)
        root.get_style_context().add_class("overlay-card")
        self.add(root)

        # Header row: orb + state/detail + close
        header = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=12)
        root.pack_start(header, False, False, 0)

        # Pure GTK3 orb (no python3-gi-cairo dependency)
        self.orb_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=3)
        self.orb_box.set_size_request(48, 48)
        self.orb_box.set_halign(Gtk.Align.CENTER)
        self.orb_box.set_valign(Gtk.Align.CENTER)
        self.orb_box.get_style_context().add_class("orb-box")

        self.orb_overlay = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=3)
        self.orb_overlay.set_halign(Gtk.Align.CENTER)
        self.orb_overlay.set_valign(Gtk.Align.CENTER)
        self.orb_box.pack_start(self.orb_overlay, True, False, 0)

        self.wave_bars: list[Gtk.Box] = []
        for _ in range(5):
            bar = Gtk.Box()
            bar.set_size_request(3, 8)
            bar.set_valign(Gtk.Align.CENTER)
            bar.get_style_context().add_class("wave-bar")
            self.wave_bars.append(bar)
            self.orb_overlay.pack_start(bar, False, False, 0)

        self.orb_glyph = Gtk.Label(label="F")
        self.orb_glyph.get_style_context().add_class("orb-glyph")
        self.orb_overlay.pack_start(self.orb_glyph, False, False, 0)

        header.pack_start(self.orb_box, False, False, 0)

        meta = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=3)
        header.pack_start(meta, True, True, 0)

        top_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        meta.pack_start(top_row, False, False, 0)

        self.state_label = Gtk.Label(label="Wake detected")
        self.state_label.set_xalign(0)
        self.state_label.get_style_context().add_class("state-chip")
        top_row.pack_start(self.state_label, False, False, 0)

        self.mic_label = Gtk.Label(label="Mic active")
        self.mic_label.set_xalign(0)
        self.mic_label.get_style_context().add_class("mic-label")
        top_row.pack_start(self.mic_label, False, False, 0)

        self.detail_label = Gtk.Label(label="Listening for your command...")
        self.detail_label.set_xalign(0)
        self.detail_label.set_line_wrap(True)
        self.detail_label.set_max_width_chars(44)
        self.detail_label.get_style_context().add_class("detail-label")
        meta.pack_start(self.detail_label, False, False, 0)

        close_btn = Gtk.Button(label="×")
        close_btn.set_tooltip_text("Dismiss overlay")
        close_btn.get_style_context().add_class("btn-secondary")
        close_btn.connect("clicked", lambda *_: self.close())
        header.pack_end(close_btn, False, False, 0)

        # Approval panel (hidden unless awaiting_approval)
        self.approval_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        self.approval_box.get_style_context().add_class("approval-box")
        self.approval_label = Gtk.Label(label="")
        self.approval_label.set_xalign(0)
        self.approval_label.set_line_wrap(True)
        self.approval_box.pack_start(self.approval_label, False, False, 0)
        ap_btns = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        for text, cls, decision in (
            ("Approve", "btn-success", "approve"),
            ("Deny", "btn-secondary", "deny"),
            ("Cancel", "btn-danger", "cancel"),
        ):
            b = Gtk.Button(label=text)
            b.get_style_context().add_class(cls)
            b.connect("clicked", self._on_approval, decision)
            ap_btns.pack_start(b, False, False, 0)
        self.approval_box.pack_start(ap_btns, False, False, 0)
        root.pack_start(self.approval_box, False, False, 0)

        # Inline text fallback / editable transcript row
        self.input_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        self.entry = Gtk.Entry()
        self.entry.set_placeholder_text("Type a task or edit transcript...")
        self.entry.get_style_context().add_class("task-entry")
        self.entry.connect("activate", self._on_send_text)
        self.input_box.pack_start(self.entry, True, True, 0)
        send_btn = Gtk.Button(label="Send")
        send_btn.get_style_context().add_class("btn-primary")
        send_btn.connect("clicked", self._on_send_text)
        self.input_box.pack_start(send_btn, False, False, 0)
        root.pack_start(self.input_box, False, False, 0)

        # Controls bar
        controls = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
        root.pack_start(controls, False, False, 0)

        self.speak_btn = Gtk.Button(label="Speak")
        self.speak_btn.get_style_context().add_class("btn-primary")
        self.speak_btn.connect("clicked", self._on_speak_toggle)
        controls.pack_start(self.speak_btn, False, False, 0)

        self.mute_btn = Gtk.Button(label="Mute")
        self.mute_btn.get_style_context().add_class("btn-secondary")
        self.mute_btn.connect("clicked", self._on_mute_toggle)
        controls.pack_start(self.mute_btn, False, False, 0)

        self.type_btn = Gtk.Button(label="Type")
        self.type_btn.get_style_context().add_class("btn-secondary")
        self.type_btn.connect("clicked", self._on_type_toggle)
        controls.pack_start(self.type_btn, False, False, 0)

        self.stop_btn = Gtk.Button(label="Stop")
        self.stop_btn.get_style_context().add_class("btn-danger")
        self.stop_btn.connect("clicked", self._on_stop)
        controls.pack_start(self.stop_btn, False, False, 0)

        self.connect("key-press-event", self._on_key_press)

        self.show_all()
        self.approval_box.hide()
        self.input_box.hide()

        GLib.timeout_add(350, self._poll_service)
        GLib.timeout_add(50, self._tick_animation)

    def _update_orb_visual(self) -> None:
        ctx = self.orb_box.get_style_context()
        for cls in (
            "state-idle",
            "state-planning",
            "state-verifying",
            "state-awaiting_approval",
            "state-cancelled",
            "state-complete",
            "state-error",
        ):
            ctx.remove_class(cls)
        ctx.add_class(f"state-{self.current_state}")

        animated_bars = self.current_state in ("listening", "speaking", "planning", "verifying")
        is_indigo = self.current_state in ("planning", "verifying")
        if animated_bars:
            self.orb_glyph.hide()
            for idx, bar in enumerate(self.wave_bars):
                bctx = bar.get_style_context()
                if is_indigo:
                    bctx.add_class("indigo")
                else:
                    bctx.remove_class("indigo")
                h = int(6 + 16 * abs(math.sin(self.phase * 2.6 + idx * 0.75)))
                bar.set_size_request(3, h)
                bar.show()
        else:
            for bar in self.wave_bars:
                bar.hide()
            glyphs = {
                "wake_detected": "!",
                "transcribing": "...",
                "executing": "RUN",
                "awaiting_approval": "!",
                "complete": "OK",
                "error": "ERR",
                "cancelled": "X",
            }
            self.orb_glyph.set_text(glyphs.get(self.current_state, "F"))
            self.orb_glyph.show()

    def _tick_animation(self) -> bool:
        if self.current_state in ("listening", "speaking", "planning", "verifying"):
            self.phase += 0.16
            self._update_orb_visual()
        return True

    def _poll_service(self) -> bool:
        try:
            snap = ipc_call("dashboard.snapshot")
        except Exception as err:
            self.current_state = "error"
            self.state_label.set_text("Disconnected")
            self.detail_label.set_text(str(err))
            self._update_orb_visual()
            return True

        voice = snap.get("voice") or {}
        overlay = voice.get("overlay") or {"state": "idle", "label": "Idle", "mic_active": False, "muted": False}
        cfg = voice.get("config") or {}
        tasks = snap.get("tasks") or []

        pending_ap = next((t for t in reversed(tasks) if t.get("pending_approval")), None)
        active_task = next(
            (t for t in reversed(tasks) if t.get("state") not in ("verified", "partial", "failed", "cancelled")),
            None,
        )

        self.voice_muted = bool(overlay.get("muted") or cfg.get("muted"))
        self.active_cancel_task_id = active_task.get("task_id") if active_task else None

        if pending_ap:
            self.current_state = "awaiting_approval"
            self.state_label.set_text("Awaiting approval")
            ap = pending_ap["pending_approval"]
            self.detail_label.set_text(f"{pending_ap['task_id']}: {ap['summary']}")
            self.approval_label.set_text(f"[{ap['risk_level']}] {ap['summary']}")
            self.active_approval_task_id = pending_ap["task_id"]
            self.approval_box.show_all()
        else:
            self.active_approval_task_id = None
            self.approval_box.hide()
            v_state = overlay.get("state", "idle")
            if v_state != "idle":
                self.current_state = v_state
                self.state_label.set_text(overlay.get("label") or v_state)
                detail = (
                    overlay.get("assistant_reply")
                    or (f'Heard: "{overlay["transcript"]}"' if overlay.get("transcript") else None)
                    or ("Microphone active — press Stop or Escape." if overlay.get("mic_active") else overlay.get("label", ""))
                )
                self.detail_label.set_text(detail)
            elif active_task:
                t_state = active_task["state"]
                self.current_state = "planning" if t_state == "selecting_skills" else t_state
                self.state_label.set_text(t_state.replace("_", " ").title())
                self.detail_label.set_text(f"Task {active_task['task_id']} ({t_state})")
            else:
                self.current_state = "idle"
                self.state_label.set_text("Idle")
                wake_phrase = cfg.get("wake_phrase", "Hey Forge")
                self.detail_label.set_text(f'Say "{wake_phrase}", press Speak, or Type.')

        self.mic_label.set_text("Mic muted" if self.voice_muted else ("Mic active" if overlay.get("mic_active") else "Mic off"))
        is_listening = self.current_state in ("listening", "wake_detected")
        is_transcribing = self.current_state == "transcribing"
        self.speak_btn.set_label("Stop Mic" if is_listening else ("Cancel STT" if is_transcribing else "Speak"))
        self.mute_btn.set_label("Unmute" if self.voice_muted else "Mute")
        self.stop_btn.set_visible(self.current_state not in ("idle", "complete"))

        transcript = overlay.get("transcript")
        if transcript and transcript != self.last_transcript and self.current_state == "complete":
            self.last_transcript = transcript
            self.entry.set_text(transcript)

        self._update_orb_visual()

        # Auto-hide after 8s of idle when launched automatically by wake word
        if self.auto_hide and self.current_state == "idle" and not self.input_box.get_visible():
            if self.idle_since is None:
                self.idle_since = time.monotonic()
            elif time.monotonic() - self.idle_since >= 8.0:
                self.close()
                return False
        else:
            self.idle_since = None

        return True

    def _on_speak_toggle(self, *_args: Any) -> None:
        is_active = self.current_state in ("listening", "wake_detected", "transcribing")
        try:
            ipc_call("voice.session.stop" if is_active else "voice.session.start")
        except Exception as err:
            self.detail_label.set_text(f"Voice error: {err}")

    def _on_mute_toggle(self, *_args: Any) -> None:
        try:
            ipc_call("voice.config.set", {"muted": not self.voice_muted})
        except Exception as err:
            self.detail_label.set_text(f"Mute error: {err}")

    def _on_type_toggle(self, *_args: Any) -> None:
        if self.input_box.get_visible():
            self.input_box.hide()
        else:
            self.input_box.show_all()
            self.entry.grab_focus()

    def _on_send_text(self, *_args: Any) -> None:
        text = self.entry.get_text().strip()
        if not text:
            return
        try:
            res = ipc_call("task.submit", {"task": text})
            self.entry.set_text("")
            self.input_box.hide()
            self.detail_label.set_text(f"Submitted {res.get('task_id', 'task')}")
        except Exception as err:
            self.detail_label.set_text(f"Submit error: {err}")

    def _on_stop(self, *_args: Any) -> None:
        try:
            ipc_call("voice.session.stop")
            if self.active_cancel_task_id:
                ipc_call("task.cancel", {"task_id": self.active_cancel_task_id})
        except Exception as err:
            self.detail_label.set_text(f"Stop error: {err}")

    def _on_approval(self, _btn: Gtk.Button, decision: str) -> None:
        if not self.active_approval_task_id:
            return
        try:
            ipc_call("task.approve", {"task_id": self.active_approval_task_id, "decision": decision})
        except Exception as err:
            self.detail_label.set_text(f"Approval error: {err}")

    def _on_key_press(self, _widget: Gtk.Widget, event: Gdk.EventKey) -> bool:
        if event.keyval == Gdk.KEY_Escape:
            if self.input_box.get_visible():
                self.input_box.hide()
            else:
                self._on_stop()
            return True
        return False


class OverlayApp(Gtk.Application):
    def __init__(self, auto_hide: bool) -> None:
        super().__init__(
            application_id="local.forgeos.ambient-overlay",
            flags=Gio.ApplicationFlags.FLAGS_NONE,
        )
        self.auto_hide = auto_hide
        self.win: AmbientOverlayWindow | None = None

    def do_activate(self) -> None:
        provider = Gtk.CssProvider()
        provider.load_from_data(CSS)
        screen = Gdk.Screen.get_default()
        if screen:
            Gtk.StyleContext.add_provider_for_screen(
                screen, provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION
            )
        if self.win is None or not self.win.get_visible():
            self.win = AmbientOverlayWindow(self, auto_hide=self.auto_hide)
        else:
            self.win.idle_since = None
        self.win.present()


def main() -> int:
    parser = argparse.ArgumentParser(description="ForgeOS Native Ambient Overlay")
    parser.add_argument("--auto-hide", action="store_true", help="Auto-close after idle timeout")
    args, remaining = parser.parse_known_args()
    app = OverlayApp(auto_hide=args.auto_hide)
    return app.run([sys.argv[0], *remaining])


if __name__ == "__main__":
    raise SystemExit(main())
