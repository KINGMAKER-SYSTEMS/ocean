#!/usr/bin/env python3
"""The closed allow-list of desktop actions the pool runs in a box, as exact argv.

A leased box is a whole computer (Xvfb, a window manager, Chromium), not only
a browser. These actions let an agent use all of it: move and click the
mouse, drag, type, press keys, scroll, and look at the screen.

Everything here is pure. ``build_plan`` turns an action name and its JSON
parameters into a ``Plan``: one or more argv lists for ``xdotool`` (or ``cat``
for the screenshot) plus limits. ``parse_output`` turns the result into what
the HTTP layer returns. ``PoolService.desktop_action`` runs the plan with
``DockerRuntime.exec_box``, which is ``docker exec`` with an argv list: no
shell ever parses a parameter, so text such as ``$(reboot)`` or ``; rm -rf /``
is typed, never run. Every number is a checked integer inside the screen,
every key and button comes from a fixed table, and unknown actions and
unknown parameters are refused.

Screenshot: the box's Xvfb runs with ``-fbdir``, which keeps the live screen
as an XWD file on the box's tmpfs. The pool reads that file and converts it
to PNG here with the standard library, so the image needs no screenshot tool.
"""

from __future__ import annotations

import struct
import zlib
from dataclasses import dataclass

from pool_service import PoolError

# The box's screen. Must match BROWSER_SCREEN in the Dockerfile and SCREEN_DIR in entrypoint.sh.
SCREEN_WIDTH = 1280
SCREEN_HEIGHT = 800
SCREEN_FILE = "/tmp/ocean-screen/Xvfb_screen0"

MAX_TEXT_LENGTH = 2000
MAX_CLICKS = 3
MAX_SCROLL = 20
SMALL_OUTPUT_BYTES = 64 * 1024
# 32-bit pixels plus the XWD header, window name and colour map.
SCREENSHOT_MAX_BYTES = SCREEN_WIDTH * SCREEN_HEIGHT * 4 + 64 * 1024
INPUT_TIMEOUT = 15.0
TYPE_TIMEOUT = 60.0
CAPTURE_TIMEOUT = 15.0

BUTTONS = {"left": "1", "middle": "2", "right": "3"}
SCROLL_BUTTONS = {"up": "4", "down": "5", "left": "6", "right": "7"}
MODIFIERS = ("ctrl", "alt", "shift", "super")
KEYS = {
    "enter": "Return", "tab": "Tab", "escape": "Escape", "backspace": "BackSpace", "delete": "Delete",
    "insert": "Insert", "home": "Home", "end": "End", "page_up": "Prior", "page_down": "Next",
    "up": "Up", "down": "Down", "left": "Left", "right": "Right", "space": "space",
    "minus": "minus", "equal": "equal", "comma": "comma", "period": "period", "slash": "slash",
    "backslash": "backslash", "semicolon": "semicolon", "apostrophe": "apostrophe", "grave": "grave",
    "bracket_left": "bracketleft", "bracket_right": "bracketright",
    **{letter: letter for letter in "abcdefghijklmnopqrstuvwxyz"},
    **{digit: digit for digit in "0123456789"},
    **{f"f{n}": f"F{n}" for n in range(1, 13)},
}

# Actions that change the box; the daemon refuses these while the operator holds control.
MUTATING = frozenset({"move", "click", "drag", "type", "key", "scroll"})
READ_ONLY = frozenset({"screenshot", "screen_size"})
ACTIONS = tuple(sorted(MUTATING | READ_ONLY))

PARAMETERS = {
    "move": {"x", "y"},
    "click": {"x", "y", "button", "count"},
    "drag": {"x1", "y1", "x2", "y2"},
    "type": {"text"},
    "key": {"key"},
    "scroll": {"x", "y", "direction", "amount"},
    "screenshot": set(),
    "screen_size": set(),
}


@dataclass(frozen=True)
class Plan:
    """Exact argv steps for one action, run in order inside the box.

    ``output`` says how the last step's stdout is read: ``none``, ``xwd`` (the
    screen file, turned into PNG) or ``screen`` (no step: the fixed size).
    ``on_failure`` steps run, best effort, only when a step fails, to leave
    the box in a sane state (a drag that died must not keep the button down).
    """

    action: str
    steps: tuple[tuple[str, ...], ...]
    output: str = "none"
    max_output_bytes: int = SMALL_OUTPUT_BYTES
    timeout_seconds: float = INPUT_TIMEOUT
    on_failure: tuple[tuple[str, ...], ...] = ()

    @property
    def mutates(self):
        return self.action in MUTATING


def _bad(message, code="invalid_action"):
    return PoolError(400, code, message)


def _integer(params, name, low, high, default=None):
    value = params.get(name, default)
    # bool is an int subclass; a JSON true must not become a coordinate or a count.
    if type(value) is not int or not low <= value <= high:
        raise _bad(f"{name} must be an integer from {low} to {high}")
    return value


def _point(params, x="x", y="y"):
    return (str(_integer(params, x, 0, SCREEN_WIDTH - 1)), str(_integer(params, y, 0, SCREEN_HEIGHT - 1)))


def _choice(params, name, table, default=None):
    value = params.get(name, default)
    if not isinstance(value, str) or value not in table:
        raise _bad(f"{name} must be one of " + ", ".join(table))
    return table[value]


def key_combo(key):
    """``ctrl+shift+t`` -> the xdotool spelling, from fixed tables only; anything else is refused."""
    if not isinstance(key, str) or not 1 <= len(key) <= 64:
        raise _bad("key must name a key such as enter, or a combination such as ctrl+shift+t")
    *modifiers, last = key.lower().split("+")
    if last not in KEYS or any(m not in MODIFIERS for m in modifiers) or len(set(modifiers)) != len(modifiers):
        raise _bad("key must be [ctrl+][alt+][shift+][super+]<key>; keys: " + ", ".join(sorted(KEYS)))
    return "+".join([*modifiers, KEYS[last]])


def _text(params):
    text = params.get("text")
    if not isinstance(text, str) or not 1 <= len(text) <= MAX_TEXT_LENGTH:
        raise _bad(f"text must be 1 to {MAX_TEXT_LENGTH} characters")
    # Newline and tab are typed as Enter and Tab. Other control characters and lone surrogates
    # cannot be typed (and a NUL or a surrogate cannot even be passed as an argument).
    if any((ch < " " and ch not in "\n\t") or ch == "\x7f" or 0xD800 <= ord(ch) <= 0xDFFF for ch in text):
        raise _bad("text must not contain control characters other than newline and tab; use key for the rest")
    return text


def build_plan(action, params=None):
    """The exact plan for ``action``; anything outside the allow-list is a 400."""
    if params is None:
        params = {}
    if not isinstance(params, dict):
        raise _bad("parameters must be an object")
    if not isinstance(action, str) or action not in PARAMETERS:
        raise _bad("unknown action; allowed: " + ", ".join(ACTIONS))
    unknown = sorted(str(name) for name in params if name not in PARAMETERS[action])
    if unknown:
        raise _bad(f"{action} does not take: " + ", ".join(unknown)[:200])
    if action == "move":
        return Plan(action, (("xdotool", "mousemove", *_point(params)),))
    if action == "click":
        button = _choice(params, "button", BUTTONS, "left")
        count = str(_integer(params, "count", 1, MAX_CLICKS, 1))
        return Plan(action, (("xdotool", "mousemove", *_point(params),
                              "click", "--repeat", count, "--delay", "60", button),))
    if action == "drag":
        start, end = _point(params, "x1", "y1"), _point(params, "x2", "y2")
        middle = (str((int(start[0]) + int(end[0])) // 2), str((int(start[1]) + int(end[1])) // 2))
        # Press, pause, pass through the midpoint, pause, release: many apps ignore a drag with no motion events.
        return Plan(action, (("xdotool", "mousemove", *start, "mousedown", "1", "sleep", "0.15",
                              "mousemove", *middle, "sleep", "0.05", "mousemove", *end, "sleep", "0.15",
                              "mouseup", "1"),),
                    on_failure=(("xdotool", "mouseup", "1"),))
    if action == "type":
        # `--` ends xdotool's options, so text starting with a dash is still text.
        return Plan(action, (("xdotool", "type", "--clearmodifiers", "--delay", "8", "--", _text(params)),),
                    timeout_seconds=TYPE_TIMEOUT)
    if action == "key":
        return Plan(action, (("xdotool", "key", "--clearmodifiers", "--", key_combo(params.get("key"))),))
    if action == "scroll":
        button = _choice(params, "direction", SCROLL_BUTTONS)
        amount = str(_integer(params, "amount", 1, MAX_SCROLL, 3))
        return Plan(action, (("xdotool", "mousemove", *_point(params),
                              "click", "--repeat", amount, "--delay", "20", button),))
    if action == "screenshot":
        return Plan(action, (("cat", SCREEN_FILE),), "xwd", SCREENSHOT_MAX_BYTES, CAPTURE_TIMEOUT)
    return Plan(action, (), "screen")


# XWD (X Window Dump, version 7): a 100-byte header of 25 CARD32s, the window
# name, ``ncolors`` 12-byte colour entries, then the pixels.
XWD_HEADER = 100
XWD_VERSION = 7
XWD_ZPIXMAP = 2


def _bad_screen(why):
    return PoolError(502, "bad_output", f"the box's screen file is not a usable XWD image: {why}")


def _chunk(kind, body):
    return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))


def xwd_to_png(data):
    """Convert a 24/32-bit true-colour XWD image to PNG; returns (png bytes, width, height)."""
    if len(data) < XWD_HEADER:
        raise _bad_screen("too short")
    order = ">" if struct.unpack_from(">I", data, 4)[0] == XWD_VERSION else "<"
    fields = struct.unpack_from(order + "25I", data, 0)
    header_size, version, pixmap_format, _depth, width, height = fields[:6]
    byte_order, bits_per_pixel, bytes_per_line = fields[7], fields[11], fields[12]
    red, green, blue, ncolors = fields[14], fields[15], fields[16], fields[19]
    if version != XWD_VERSION or pixmap_format != XWD_ZPIXMAP:
        raise _bad_screen("not a version 7 ZPixmap")
    if not (1 <= width <= 8192 and 1 <= height <= 8192):
        raise _bad_screen("unreasonable size")
    pixel = bits_per_pixel // 8
    if bits_per_pixel not in (24, 32) or (red, green, blue) != (0xFF0000, 0xFF00, 0xFF):
        raise _bad_screen("not 24-bit true colour")
    if not (XWD_HEADER <= header_size <= 4096 and ncolors <= 4096 and width * pixel <= bytes_per_line <= width * 8):
        raise _bad_screen("inconsistent header")
    start = header_size + ncolors * 12
    if len(data) < start + bytes_per_line * height:
        raise _bad_screen("truncated pixels")
    # Where the red, green and blue bytes sit inside one pixel as stored.
    if byte_order == 0:  # least significant byte first: B G R [X]
        offsets = (2, 1, 0)
    else:  # most significant first: [X] R G B
        offsets = (pixel - 3, pixel - 2, pixel - 1)
    row_bytes = width * pixel
    raw = bytearray((width * 3 + 1) * height)
    view = memoryview(data)
    for y in range(height):
        row = view[start + y * bytes_per_line:start + y * bytes_per_line + row_bytes]
        out = y * (width * 3 + 1) + 1  # byte 0 of each PNG row is the filter type, 0 = none
        for channel, offset in enumerate(offsets):
            raw[out + channel:out + width * 3:3] = row[offset::pixel]
    png = (b"\x89PNG\r\n\x1a\n"
           + _chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
           + _chunk(b"IDAT", zlib.compress(bytes(raw), 6))
           + _chunk(b"IEND", b""))
    return png, width, height


def parse_output(plan, data):
    """What the action returns: None, PNG bytes, or a small JSON-ready value."""
    if plan.output == "none":
        return None
    if plan.output == "screen":
        return {"width": SCREEN_WIDTH, "height": SCREEN_HEIGHT}
    if plan.output == "xwd":
        return xwd_to_png(data)[0]
    raise PoolError(500, "unknown_output", plan.output)


def perform(execute, action, params=None):
    """Build, run and parse one action. ``execute(argv, timeout_seconds, max_output_bytes) -> bytes`` runs a step."""
    plan = build_plan(action, params)
    data = b""
    try:
        for step in plan.steps:
            data = execute(step, plan.timeout_seconds, plan.max_output_bytes)
    except Exception:
        for step in plan.on_failure:
            try:
                execute(step, INPUT_TIMEOUT, SMALL_OUTPUT_BYTES)
            except Exception:  # noqa: BLE001 - best effort; the first failure is the one reported
                pass
        raise
    return parse_output(plan, data)
