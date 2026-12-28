#!/usr/bin/env python3
"""ForgeOS Native Siri-Inspired Ambient Overlay (GTK3 + pycairo->GdkPixbuf over UDS IPC).

Connects directly to the local ForgeOS Unix domain socket (`service.sock`) using
`service.token` (0600). Renders a luminous, multi-layered Apple Siri-style fluid orb
with an integrated audio-reactive sine-wave shimmer using pycairo -> GdkPixbuf
(no python3-gi-cairo required).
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

import cairo
import gi

gi.require_version("Gtk", "3.0")
gi.require_version("Gdk", "3.0")
gi.require_version("GdkPixbuf", "2.0")
from gi.repository import Gdk, GdkPixbuf, Gio, GLib, Gtk  # noqa: E402

IPC_PROTOCOL_VERSION = 1
ORB_SIZE = 74

# Palette per state: (c1, c2, c3, c4) RGB tuples in 0..1 for additive Siri petals
STATE_PALETTES: dict[str, tuple[tuple[float, float, float], ...]] = {
    "idle": (
        (0.35, 0.45, 0.62),
        (0.22, 0.35, 0.55),
        (0.30, 0.34, 0.56),
        (0.20, 0.44, 0.58),
    ),
    "wake_detected": (
        (0.05, 0.65, 1.00),
        (0.39, 0.40, 0.95),
        (0.66, 0.33, 0.97),
        (0.18, 0.83, 0.75),
    ),
    "listening": (
        (0.05, 0.65, 1.00),
        (0.39, 0.40, 0.95),
        (0.66, 0.33, 0.97),
        (0.18, 0.83, 0.75),
    ),
    "transcribing": (
        (0.05, 0.65, 1.00),
        (0.25, 0.56, 0.98),
        (0.50, 0.42, 0.96),
        (0.18, 0.83, 0.75),
    ),
    "planning": (
        (0.39, 0.40, 0.95),
        (0.66, 0.33, 0.97),
        (0.22, 0.55, 0.98),
        (0.55, 0.36, 0.96),
    ),
    "verifying": (
        (0.39, 0.40, 0.95),
        (0.18, 0.83, 0.75),
        (0.58, 0.36, 0.96),
        (0.05, 0.65, 1.00),
    ),
    "executing": (
        (0.05, 0.65, 1.00),
        (0.18, 0.83, 0.75),
        (0.39, 0.40, 0.95),
        (0.05, 0.78, 0.95),
    ),
    "speaking": (
        (0.05, 0.65, 1.00),
        (0.18, 0.83, 0.75),
        (0.66, 0.33, 0.97),
        (0.39, 0.40, 0.95),
    ),
    "awaiting_approval": (
        (0.96, 0.62, 0.04),
        (0.98, 0.75, 0.14),
        (0.92, 0.45, 0.08),
        (0.98, 0.68, 0.20),
    ),
    "complete": (
        (0.06, 0.73, 0.51),
        (0.18, 0.83, 0.75),
        (0.05, 0.65, 0.85),
        (0.12, 0.78, 0.58),
    ),
    "error": (
        (0.94, 0.27, 0.27),
        (0.98, 0.44, 0.52),
        (0.86, 0.18, 0.30),
        (0.95, 0.35, 0.25),
    ),
    "cancelled": (
        (0.96, 0.62, 0.04),
        (0.75, 0.52, 0.22),
        (0.85, 0.50, 0.12),
        (0.60, 0.46, 0.28),
    ),
}

CSS = b"""
window.siri-window {
    background-color: transparent;
}
.siri-capsule {
    background-color: rgba(11, 16, 32, 0.92);
    border-radius: 30px;
    border: 1.5px solid rgba(14, 165, 255, 0.45);
    padding: 10px 14px 10px 10px;
    box-shadow: 0 12px 32px rgba(0, 0, 0, 0.48);
}
.siri-capsule.state-idle {
    border-color: rgba(148, 163, 184, 0.28);
}
.siri-capsule.state-planning, .siri-capsule.state-verifying {
    border-color: rgba(99, 102, 241, 0.65);
}
.siri-capsule.state-awaiting_approval, .siri-capsule.state-cancelled {
    border-color: rgba(245, 158, 11, 0.82);
}
.siri-capsule.state-complete {
    border-color: rgba(16, 185, 129, 0.65);
}
.siri-capsule.state-error {
    border-color: rgba(239, 68, 68, 0.75);
}
button.orb-button {
    background: transparent;
    border: none;
    padding: 0;
    box-shadow: none;
    border-radius: 38px;
}
button.orb-button:hover {
    background: rgba(255, 255, 255, 0.04);
}
.caption-primary {
    font-size: 13px;
    font-weight: 600;
    color: #F8FAFC;
}
.caption-sub {
    font-size: 11px;
    font-weight: 600;
    color: #94A3B8;
}
.caption-sub.active {
    color: #38BDF8;
}
button.pill-icon {
    background: rgba(255, 255, 255, 0.06);
    color: #CBD5E1;
    border: 1px solid rgba(255, 255, 255, 0.09);
    border-radius: 14px;
    min-width: 28px;
    min-height: 28px;
    padding: 2px 8px;
    font-size: 11px;
    font-weight: 600;
}
button.pill-icon:hover {
    background: rgba(14, 165, 255, 0.2);
    color: #F8FAFC;
    border-color: rgba(14, 165, 255, 0.45);
}
button.pill-icon.danger {
    background: rgba(239, 68, 68, 0.22);
    color: #FCA5A5;
    border-color: rgba(239, 68, 68, 0.5);
}
button.pill-icon.muted-on {
    background: rgba(245, 158, 11, 0.22);
    color: #FCD34D;
    border-color: rgba(245, 158, 11, 0.5);
}
.approval-box {
    background-color: rgba(245, 158, 11, 0.14);
    border: 1px solid rgba(245, 158, 11, 0.72);
    border-radius: 16px;
    padding: 9px 12px;
}
.approval-text {
    font-size: 12px;
    color: #FEF3C7;
}
button.btn-primary {
    background: #0EA5FF;
    color: #04111D;
    font-weight: 700;
    border-radius: 12px;
    border: none;
    padding: 5px 12px;
    font-size: 12px;
}
button.btn-secondary {
    background: rgba(15, 23, 42, 0.9);
    color: #F8FAFC;
    border-radius: 12px;
    border: 1px solid #334155;
    padding: 5px 12px;
    font-size: 12px;
}
button.btn-success {
    background: rgba(16, 185, 129, 0.24);
    color: #6EE7B7;
    border-radius: 12px;
    border: 1px solid #10B981;
    padding: 5px 12px;
    font-size: 12px;
    font-weight: 700;
}
button.btn-danger {
    background: rgba(239, 68, 68, 0.24);
    color: #FCA5A5;
    border-radius: 12px;
    border: 1px solid #EF4444;
    padding: 5px 12px;
    font-size: 12px;
    font-weight: 700;
}
entry.task-entry {
    background: rgba(7, 11, 24, 0.92);
    color: #F8FAFC;
    border: 1px solid rgba(14, 165, 255, 0.4);
    border-radius: 12px;
    padding: 6px 10px;
    font-size: 12px;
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
        s.settimeout(1.5)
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


def render_siri_orb_pixbuf(
    state: str,
    phase: float,
    audio_level: float,
    size: int = ORB_SIZE,
    reduced_motion: bool = False,
) -> GdkPixbuf.Pixbuf:
    """Render an Apple Siri-inspired luminous fluid orb with an integrated sine-wave shimmer.

    Uses pycairo ImageSurface -> BGRA-to-RGBA swizzle -> GdkPixbuf (zero gi-cairo needed).
    """
    surf = cairo.ImageSurface(cairo.FORMAT_ARGB32, size, size)
    cr = cairo.Context(surf)
    cx = size / 2.0
    cy = size / 2.0
    level = max(0.0, min(1.0, float(audio_level)))
    palette = STATE_PALETTES.get(state, STATE_PALETTES["idle"])
    t = 0.0 if reduced_motion else phase

    active = state not in ("idle", "complete", "cancelled", "error")
    pulse = (0.14 * level + 0.04 * math.sin(t * 2.2)) if active else 0.0
    base_r = size * (0.36 + 0.05 * pulse)

    # 1. Soft outer ambient halo
    halo_r = size * (0.48 + 0.02 * level)
    halo = cairo.RadialGradient(cx, cy, base_r * 0.55, cx, cy, halo_r)
    r0, g0, b0 = palette[0]
    halo_alpha = (0.34 + 0.25 * level) if active else 0.16
    halo.add_color_stop_rgba(0.0, r0, g0, b0, halo_alpha)
    halo.add_color_stop_rgba(1.0, r0, g0, b0, 0.0)
    cr.set_source(halo)
    cr.arc(cx, cy, halo_r, 0, 2 * math.pi)
    cr.fill()

    # 2. Dark glass sphere core (clipped to sphere radius)
    cr.save()
    cr.arc(cx, cy, base_r, 0, 2 * math.pi)
    cr.clip()

    core_grad = cairo.RadialGradient(cx - base_r * 0.25, cy - base_r * 0.25, 2.0, cx, cy, base_r)
    core_grad.add_color_stop_rgba(0.0, 0.11, 0.17, 0.30, 0.96)
    core_grad.add_color_stop_rgba(1.0, 0.03, 0.05, 0.11, 0.98)
    cr.set_source(core_grad)
    cr.paint()

    # 3. Four overlapping rotating iridescent Siri fluid petals (additive glow)
    cr.set_operator(cairo.OPERATOR_ADD)
    orbit_scale = base_r * (0.26 + 0.16 * level) if active else base_r * 0.16
    blob_r = base_r * (0.76 + 0.18 * level) if active else base_r * 0.64
    for idx, (pr, pg, pb) in enumerate(palette):
        ang = t * (1.1 + idx * 0.35) + idx * (math.pi / 2.0)
        ox = cx + math.cos(ang) * orbit_scale * (1.0 if idx % 2 == 0 else 0.8)
        oy = cy + math.sin(ang * 1.15) * orbit_scale
        grad = cairo.RadialGradient(ox, oy, 1.0, ox, oy, blob_r)
        peak_a = (0.62 + 0.24 * level) if active else 0.34
        grad.add_color_stop_rgba(0.0, pr, pg, pb, peak_a)
        grad.add_color_stop_rgba(0.55, pr, pg, pb, peak_a * 0.42)
        grad.add_color_stop_rgba(1.0, pr, pg, pb, 0.0)
        cr.set_source(grad)
        cr.arc(ox, oy, blob_r, 0, 2 * math.pi)
        cr.fill()

    # 4. Integrated subtle Siri sine-wave shimmer ribbon (listening / speaking / wake)
    if state in ("listening", "speaking", "wake_detected", "transcribing"):
        wave_amp = base_r * (
            0.14 + 0.34 * (level if state == "listening" else (0.35 + 0.25 * abs(math.sin(t * 2.4))))
        )
        for wave_idx, (wr, wg, wb, freq, speed, width) in enumerate(
            (
                (0.55, 0.92, 1.00, 2.2, 3.6, 2.0),
                (0.76, 0.56, 1.00, 3.1, -2.9, 1.4),
            )
        ):
            cr.set_source_rgba(wr, wg, wb, 0.78 if wave_idx == 0 else 0.55)
            cr.set_line_width(width)
            steps = 28
            for i in range(steps + 1):
                u = i / steps  # 0..1 across sphere diameter
                x = cx - base_r + u * (2.0 * base_r)
                envelope = math.sin(u * math.pi) ** 1.5
                y = cy + math.sin(u * math.pi * freq + t * speed + wave_idx) * wave_amp * envelope
                if i == 0:
                    cr.move_to(x, y)
                else:
                    cr.line_to(x, y)
            cr.stroke()

    # 5. Specular glass highlight + subtle inner rim
    cr.set_operator(cairo.OPERATOR_OVER)
    spec = cairo.RadialGradient(
        cx - base_r * 0.32,
        cy - base_r * 0.36,
        1.0,
        cx - base_r * 0.28,
        cy - base_r * 0.28,
        base_r * 0.65,
    )
    spec.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.42)
    spec.add_color_stop_rgba(0.5, 1.0, 1.0, 1.0, 0.08)
    spec.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.0)
    cr.set_source(spec)
    cr.paint()
    cr.restore()

    # Thin luminous glass rim
    cr.set_source_rgba(r0, g0, b0, 0.75 if active else 0.35)
    cr.set_line_width(1.25)
    cr.arc(cx, cy, base_r, 0, 2 * math.pi)
    cr.stroke()

    surf.flush()
    # Cairo ARGB32 on little-endian is BGRA in memory; convert to RGBA for GdkPixbuf.
    raw = bytes(surf.get_data())
    rgba = bytearray(len(raw))
    rgba[0::4] = raw[2::4]
    rgba[1::4] = raw[1::4]
    rgba[2::4] = raw[0::4]
    rgba[3::4] = raw[3::4]
    return GdkPixbuf.Pixbuf.new_from_bytes(
        GLib.Bytes.new(bytes(rgba)),
        GdkPixbuf.Colorspace.RGB,
        True,
        8,
        size,
        size,
        surf.get_stride(),
    )


class SiriOverlayWindow(Gtk.ApplicationWindow):
    def __init__(self, app: Gtk.Application, auto_hide: bool, reduced_motion: bool) -> None:
        super().__init__(application=app, title="ForgeOS")
        self.auto_hide = auto_hide
        self.reduced_motion = reduced_motion
        self.current_state = "wake_detected"
        self.phase = 0.0
        self.audio_level = 0.0
        self.display_level = 0.0
        self.idle_since: float | None = None
        self.last_transcript: str | None = None
        self.active_approval_task_id: str | None = None
        self.active_cancel_task_id: str | None = None
        self.voice_muted = False
        self.last_poll = 0.0

        # Enable RGBA alpha visual for true rounded floating pill on composited desktops.
        screen = self.get_screen()
        visual = screen.get_rgba_visual() if screen else None
        if visual is not None and screen.is_composited():
            self.set_visual(visual)
            self.set_app_paintable(True)

        self.get_style_context().add_class("siri-window")
        self.set_decorated(False)
        self.set_resizable(False)
        self.set_keep_above(True)
        self.set_skip_taskbar_hint(True)
        self.set_default_size(400, 92)

        if not os.environ.get("WAYLAND_DISPLAY"):
            display = Gdk.Display.get_default()
            monitor = display.get_primary_monitor() if display else None
            if monitor is not None:
                geo = monitor.get_geometry()
                self.move(geo.x + max(20, (geo.width - 400) // 2), geo.y + 42)

        self.capsule = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        self.capsule.get_style_context().add_class("siri-capsule")
        self.add(self.capsule)

        # Compact Siri row: clickable Orb | live caption + status | minimal icon controls
        main_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=12)
        self.capsule.pack_start(main_row, False, False, 0)

        self.orb_image = Gtk.Image()
        self.orb_image.set_from_pixbuf(
            render_siri_orb_pixbuf("wake_detected", 0.0, 0.2, reduced_motion=self.reduced_motion)
        )
        self.orb_btn = Gtk.Button()
        self.orb_btn.set_image(self.orb_image)
        self.orb_btn.set_relief(Gtk.ReliefStyle.NONE)
        self.orb_btn.set_tooltip_text("Tap orb to speak or stop")
        self.orb_btn.get_style_context().add_class("orb-button")
        self.orb_btn.connect("clicked", self._on_speak_toggle)
        main_row.pack_start(self.orb_btn, False, False, 0)

        text_col = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=3)
        text_col.set_valign(Gtk.Align.CENTER)
        main_row.pack_start(text_col, True, True, 0)

        self.caption_label = Gtk.Label(label="Listening...")
        self.caption_label.set_xalign(0)
        self.caption_label.set_line_wrap(True)
        self.caption_label.set_max_width_chars(32)
        self.caption_label.get_style_context().add_class("caption-primary")
        text_col.pack_start(self.caption_label, False, False, 0)

        self.sub_label = Gtk.Label(label="Wake detected · Mic active")
        self.sub_label.set_xalign(0)
        self.sub_label.get_style_context().add_class("caption-sub")
        text_col.pack_start(self.sub_label, False, False, 0)

        # Minimal unobtrusive right-hand action stack
        right_col = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=5)
        right_col.set_valign(Gtk.Align.CENTER)
        main_row.pack_end(right_col, False, False, 0)

        self.type_btn = Gtk.Button(label="Type")
        self.type_btn.set_tooltip_text("Type a task or edit transcript")
        self.type_btn.get_style_context().add_class("pill-icon")
        self.type_btn.connect("clicked", self._on_type_toggle)
        right_col.pack_start(self.type_btn, False, False, 0)

        self.mute_btn = Gtk.Button(label="Mute")
        self.mute_btn.set_tooltip_text("Mute / unmute microphone")
        self.mute_btn.get_style_context().add_class("pill-icon")
        self.mute_btn.connect("clicked", self._on_mute_toggle)
        right_col.pack_start(self.mute_btn, False, False, 0)

        self.stop_btn = Gtk.Button(label="×")
        self.stop_btn.set_tooltip_text("Stop or dismiss (Esc)")
        self.stop_btn.get_style_context().add_class("pill-icon")
        self.stop_btn.connect("clicked", self._on_stop_or_close)
        right_col.pack_start(self.stop_btn, False, False, 0)

        # High-contrast approval panel (only shown when awaiting_approval)
        self.approval_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        self.approval_box.get_style_context().add_class("approval-box")
        self.approval_label = Gtk.Label(label="")
        self.approval_label.set_xalign(0)
        self.approval_label.set_line_wrap(True)
        self.approval_label.set_max_width_chars(46)
        self.approval_label.get_style_context().add_class("approval-text")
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
        self.capsule.pack_start(self.approval_box, False, False, 0)

        # Inline text fallback / editable transcript
        self.input_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
        self.entry = Gtk.Entry()
        self.entry.set_placeholder_text("Ask ForgeOS or edit transcript...")
        self.entry.get_style_context().add_class("task-entry")
        self.entry.connect("activate", self._on_send_text)
        self.input_box.pack_start(self.entry, True, True, 0)
        send_btn = Gtk.Button(label="Send")
        send_btn.get_style_context().add_class("btn-primary")
        send_btn.connect("clicked", self._on_send_text)
        self.input_box.pack_start(send_btn, False, False, 0)
        self.capsule.pack_start(self.input_box, False, False, 0)

        self.connect("key-press-event", self._on_key_press)

        self.show_all()
        self.approval_box.hide()
        self.input_box.hide()

        GLib.timeout_add(33, self._tick_frame)  # ~30 FPS when active, skips redraw when idle
        GLib.timeout_add(120, self._poll_tick)

    def _set_capsule_state_class(self, state: str) -> None:
        ctx = self.capsule.get_style_context()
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
        ctx.add_class(f"state-{state}")

    def _tick_frame(self) -> bool:
        active = self.current_state not in ("idle", "complete", "cancelled", "error")
        if not active or self.reduced_motion:
            return True
        # Smoothly ease display_level toward live RMS audio_level
        self.display_level += (self.audio_level - self.display_level) * 0.35
        self.phase += 0.085
        self.orb_image.set_from_pixbuf(
            render_siri_orb_pixbuf(
                self.current_state,
                self.phase,
                self.display_level,
                reduced_motion=False,
            )
        )
        return True

    def _poll_tick(self) -> bool:
        now = time.monotonic()
        interval = 0.6 if self.current_state == "idle" else 0.14
        if now - self.last_poll < interval:
            return True
        self.last_poll = now
        return self._poll_service()

    def _poll_service(self) -> bool:
        prev_state = self.current_state
        try:
            snap = ipc_call("dashboard.snapshot")
        except Exception as err:
            self.current_state = "error"
            self.audio_level = 0.0
            self._set_capsule_state_class("error")
            self.caption_label.set_text("ForgeOS service disconnected")
            self.sub_label.set_text(str(err))
            self.orb_image.set_from_pixbuf(
                render_siri_orb_pixbuf("error", 0.0, 0.0, reduced_motion=True)
            )
            return True

        voice = snap.get("voice") or {}
        overlay = voice.get("overlay") or {
            "state": "idle",
            "label": "Idle",
            "mic_active": False,
            "muted": False,
            "audio_level": 0.0,
        }
        cfg = voice.get("config") or {}
        tasks = snap.get("tasks") or []

        pending_ap = next((t for t in reversed(tasks) if t.get("pending_approval")), None)
        active_task = next(
            (t for t in reversed(tasks) if t.get("state") not in ("verified", "partial", "failed", "cancelled")),
            None,
        )

        self.voice_muted = bool(overlay.get("muted") or cfg.get("muted"))
        self.audio_level = float(overlay.get("audio_level") or 0.0)
        self.active_cancel_task_id = active_task.get("task_id") if active_task else None

        if pending_ap:
            self.current_state = "awaiting_approval"
            ap = pending_ap["pending_approval"]
            self.caption_label.set_text("Approval required")
            self.sub_label.set_text(f"{pending_ap['task_id']} · {ap['risk_level']} risk")
            self.approval_label.set_text(f"[{ap['risk_level'].upper()}] {ap['summary']}")
            self.active_approval_task_id = pending_ap["task_id"]
            self.approval_box.show_all()
        else:
            self.active_approval_task_id = None
            self.approval_box.hide()
            v_state = overlay.get("state", "idle")
            if v_state != "idle":
                self.current_state = v_state
                primary = (
                    overlay.get("assistant_reply")
                    or (f'"{overlay["transcript"]}"' if overlay.get("transcript") else None)
                    or ("Listening..." if overlay.get("mic_active") else overlay.get("label", "Working..."))
                )
                mic_txt = "Mic muted" if self.voice_muted else ("Mic active" if overlay.get("mic_active") else "Mic off")
                self.caption_label.set_text(primary)
                self.sub_label.set_text(f"{overlay.get('label', v_state)} · {mic_txt}")
            elif active_task:
                t_state = active_task["state"]
                self.current_state = "planning" if t_state == "selecting_skills" else t_state
                self.caption_label.set_text(f"{t_state.replace('_', ' ').title()}...")
                self.sub_label.set_text(f"Task {active_task['task_id']}")
            else:
                self.current_state = "idle"
                wake_phrase = cfg.get("wake_phrase", "Hey Forge")
                self.caption_label.set_text(f'Say "{wake_phrase}" or tap orb')
                self.sub_label.set_text("Idle · Mic muted" if self.voice_muted else "Idle · Ready")

        self._set_capsule_state_class(self.current_state)
        sub_ctx = self.sub_label.get_style_context()
        if self.current_state in ("listening", "wake_detected", "speaking"):
            sub_ctx.add_class("active")
        else:
            sub_ctx.remove_class("active")

        mute_ctx = self.mute_btn.get_style_context()
        if self.voice_muted:
            self.mute_btn.set_label("Unmute")
            mute_ctx.add_class("muted-on")
        else:
            self.mute_btn.set_label("Mute")
            mute_ctx.remove_class("muted-on")

        stop_ctx = self.stop_btn.get_style_context()
        if self.current_state not in ("idle", "complete"):
            self.stop_btn.set_label("Stop")
            stop_ctx.add_class("danger")
        else:
            self.stop_btn.set_label("×")
            stop_ctx.remove_class("danger")

        # Refresh static orb immediately on state transitions (including idle / reduced-motion)
        if self.current_state != prev_state or self.reduced_motion or self.current_state == "idle":
            self.orb_image.set_from_pixbuf(
                render_siri_orb_pixbuf(
                    self.current_state,
                    self.phase,
                    self.display_level,
                    reduced_motion=self.reduced_motion,
                )
            )

        transcript = overlay.get("transcript")
        if transcript and transcript != self.last_transcript and self.current_state == "complete":
            self.last_transcript = transcript
            self.entry.set_text(transcript)

        # Auto-hide 6 seconds after returning to Idle when woken automatically
        if self.auto_hide and self.current_state == "idle" and not self.input_box.get_visible():
            if self.idle_since is None:
                self.idle_since = time.monotonic()
            elif time.monotonic() - self.idle_since >= 6.0:
                self.close()
                return False
        else:
            self.idle_since = None

        return True

    def _on_speak_toggle(self, *_args: Any) -> None:
        is_active = self.current_state in ("listening", "wake_detected", "transcribing")
        try:
            ipc_call("voice.session.stop" if is_active else "voice.session.start")
            self.last_poll = 0.0
        except Exception as err:
            self.sub_label.set_text(f"Voice error: {err}")

    def _on_mute_toggle(self, *_args: Any) -> None:
        try:
            ipc_call("voice.config.set", {"muted": not self.voice_muted})
            self.last_poll = 0.0
        except Exception as err:
            self.sub_label.set_text(f"Mute error: {err}")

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
            self.caption_label.set_text("Working on your request...")
            self.sub_label.set_text(f"Submitted {res.get('task_id', 'task')}")
            self.last_poll = 0.0
        except Exception as err:
            self.sub_label.set_text(f"Submit error: {err}")

    def _on_stop_or_close(self, *_args: Any) -> None:
        if self.current_state in ("idle", "complete"):
            self.close()
            return
        try:
            ipc_call("voice.session.stop")
            if self.active_cancel_task_id:
                ipc_call("task.cancel", {"task_id": self.active_cancel_task_id})
            self.last_poll = 0.0
        except Exception as err:
            self.sub_label.set_text(f"Stop error: {err}")

    def _on_approval(self, _btn: Gtk.Button, decision: str) -> None:
        if not self.active_approval_task_id:
            return
        try:
            ipc_call("task.approve", {"task_id": self.active_approval_task_id, "decision": decision})
            self.last_poll = 0.0
        except Exception as err:
            self.sub_label.set_text(f"Approval error: {err}")

    def _on_key_press(self, _widget: Gtk.Widget, event: Gdk.EventKey) -> bool:
        if event.keyval == Gdk.KEY_Escape:
            if self.input_box.get_visible():
                self.input_box.hide()
            else:
                self._on_stop_or_close()
            return True
        return False


class OverlayApp(Gtk.Application):
    def __init__(self, auto_hide: bool, reduced_motion: bool) -> None:
        super().__init__(
            application_id="local.forgeos.ambient-overlay",
            flags=Gio.ApplicationFlags.FLAGS_NONE,
        )
        self.auto_hide = auto_hide
        self.reduced_motion = reduced_motion
        self.win: SiriOverlayWindow | None = None

    def do_activate(self) -> None:
        settings = Gtk.Settings.get_default()
        if settings and not settings.get_property("gtk-enable-animations"):
            self.reduced_motion = True
        provider = Gtk.CssProvider()
        provider.load_from_data(CSS)
        screen = Gdk.Screen.get_default()
        if screen:
            Gtk.StyleContext.add_provider_for_screen(
                screen, provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION
            )
        if self.win is None or not self.win.get_visible():
            self.win = SiriOverlayWindow(
                self, auto_hide=self.auto_hide, reduced_motion=self.reduced_motion
            )
        else:
            self.win.idle_since = None
        self.win.present()


def main() -> int:
    parser = argparse.ArgumentParser(description="ForgeOS Native Siri-Inspired Ambient Overlay")
    parser.add_argument("--auto-hide", action="store_true", help="Auto-close after idle timeout")
    parser.add_argument("--reduced-motion", action="store_true", help="Disable orb animation")
    args, remaining = parser.parse_known_args()
    app = OverlayApp(auto_hide=args.auto_hide, reduced_motion=args.reduced_motion)
    return app.run([sys.argv[0], *remaining])


if __name__ == "__main__":
    raise SystemExit(main())
