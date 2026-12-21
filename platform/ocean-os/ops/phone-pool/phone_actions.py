#!/usr/bin/env python3
"""The closed allow-list of phone actions the pool runs, as exact adb argv.

Everything here is pure: ``build_plan`` turns an action name and its JSON
parameters into an ``ActionPlan`` (one or more ``adb -s <serial> ...`` argv
lists plus limits), and ``parse_output`` checks every step's stdout
and turns the result step's bytes into the action's result. Nothing runs here; ``phone_runner`` does that.

The device shell: ``adb shell``, ``exec-out`` and ``exec-in`` join their
arguments with spaces into ONE command line that the phone's ``sh`` parses.
An argv list alone is therefore not enough. Every argument after those
keywords is either a checked integer, a value from a fixed table, a token
from SAFE_TOKEN, or a ``shlex.quote``-d string. ``_device`` enforces that
for every step.

Unicode: ``input text`` cannot type characters outside the virtual keyboard's
key map. AOSP's InputShellCommand.sendText passes the text to
``KeyCharacterMap.getEvents`` and does not handle its null result. The
standard workaround is the ADBKeyBoard input method (GPL-2.0,
github.com/senzhk/ADBKeyBoard): ``am broadcast -a ADB_INPUT_B64 --es msg
<base64>``. ``type`` uses it only when the device says that IME is active;
otherwise non-ASCII text is refused with ``unicode_needs_ime``.
"""

from __future__ import annotations

import base64
import re
import secrets
import shlex
import sys
from dataclasses import dataclass, field
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "browser-pool"))

from pool_service import PoolError  # noqa: E402  (browser-pool has a hyphen; not a package)

# Limits.
MAX_DURATION_MS = 10_000
MAX_TEXT_LENGTH = 1000
TEXT_CHUNK = 200
MAX_URL_LENGTH = 2048
MAX_APK_BYTES = 512 * 1024 * 1024
MAX_PACKAGE_LENGTH = 255
SCREENSHOT_MAX_BYTES = 16 * 1024 * 1024
UI_DUMP_MAX_BYTES = 4 * 1024 * 1024
PACKAGES_MAX_BYTES = 1024 * 1024
SMALL_OUTPUT_BYTES = 64 * 1024
INPUT_TIMEOUT = 15.0
CAPTURE_TIMEOUT = 30.0
INSTALL_TIMEOUT = 300.0

UI_DUMP_DIR = "/data/local/tmp"
UNICODE_IME = "com.android.adbkeyboard/.AdbIME"
PNG_MAGIC = b"\x89PNG\r\n\x1a\n"

KEYCODES = {
    "home": "KEYCODE_HOME",
    "back": "KEYCODE_BACK",
    "enter": "KEYCODE_ENTER",
    "recents": "KEYCODE_APP_SWITCH",
    "power": "KEYCODE_POWER",
    "wakeup": "KEYCODE_WAKEUP",
    "delete": "KEYCODE_DEL",
    "forward_delete": "KEYCODE_FORWARD_DEL",
    "tab": "KEYCODE_TAB",
    "space": "KEYCODE_SPACE",
    "escape": "KEYCODE_ESCAPE",
    "menu": "KEYCODE_MENU",
    "search": "KEYCODE_SEARCH",
    "up": "KEYCODE_DPAD_UP",
    "down": "KEYCODE_DPAD_DOWN",
    "left": "KEYCODE_DPAD_LEFT",
    "right": "KEYCODE_DPAD_RIGHT",
    "volume_up": "KEYCODE_VOLUME_UP",
    "volume_down": "KEYCODE_VOLUME_DOWN",
}

# Actions that change the phone; the daemon refuses these while the operator holds control.
MUTATING = frozenset({"tap", "swipe", "type", "key", "install_apk", "open_url", "launch"})
READ_ONLY = frozenset({"screenshot", "ui_dump", "list_packages", "screen_size"})
ACTIONS = tuple(sorted(MUTATING | READ_ONLY))

SAFE_TOKEN = re.compile(r"[A-Za-z0-9_.,:/=+@%-]+")
SERIAL_PATTERN = re.compile(r"[A-Za-z0-9._:-]{1,64}")
PACKAGE_PATTERN = re.compile(r"[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z][A-Za-z0-9_]*)+")
SIZE_LINE = re.compile(r"^(Physical|Override) size: (\d+)x(\d+)\s*$", re.MULTILINE)
INSTALL_FAILURE = re.compile(r"Failure \[([A-Z0-9_]{1,80})")


@dataclass(frozen=True)
class Device:
    """What a plan needs to know about one phone.

    ``width`` and ``height`` are what the device reported (``screen_size``),
    not what was requested at boot. ``apk_root`` is the only directory APKs
    are installed from. ``unicode_ime`` is True once ADBKeyBoard is the active
    input method.
    """

    serial: str
    width: int
    height: int
    apk_root: Path | None = None
    unicode_ime: bool = False


@dataclass(frozen=True)
class ActionPlan:
    """Exact argv steps for one action, run in order.

    ``checks[i]`` names the check ``parse_output`` applies to step i's
    stdout (None for no check). Step ``result_step`` (default: the last)
    carries the result. ``cleanup`` steps always run afterwards, best effort.
    ``stdin_path`` is streamed to the last step.
    """

    action: str
    steps: tuple[tuple[str, ...], ...]
    output: str  # none | png | xml | packages | screen | install
    max_output_bytes: int
    timeout_seconds: float
    stdin_path: str | None = None
    mutates: bool = field(default=False)
    checks: tuple = ()
    result_step: int = -1
    cleanup: tuple[tuple[str, ...], ...] = ()


def _bad(message, code="invalid_action"):
    return PoolError(400, code, message)


def _adb(device, *args):
    if not isinstance(device.serial, str) or not SERIAL_PATTERN.fullmatch(device.serial):
        raise PoolError(500, "invalid_serial", "device serial is malformed")
    return ("adb", "-s", device.serial, *args)


def _is_quoted(arg):
    """True when ``arg`` is exactly ``shlex.quote`` of one word."""
    try:
        words = shlex.split(arg)
    except ValueError:
        return False
    return len(words) == 1 and shlex.quote(words[0]) == arg


def _device(device, service, *args):
    """``adb -s <serial> <service> <args>`` where the phone's shell parses ``args`` as one line.

    Every argument must already be a safe token or a single-quoted string;
    anything else is a programming error, refused before it can run.
    """
    for arg in args:
        if not (SAFE_TOKEN.fullmatch(arg) or _is_quoted(arg)):
            raise PoolError(500, "unsafe_argument", "device argument is neither a safe token nor quoted")
    return _adb(device, service, *args)


def _plan(action, steps, output="none", max_output=SMALL_OUTPUT_BYTES, timeout=INPUT_TIMEOUT, stdin_path=None,
          checks=(), result_step=-1, cleanup=()):
    checks = tuple(checks) + (None,) * (len(steps) - len(checks))
    return ActionPlan(action, tuple(steps), output, max_output, timeout, stdin_path, action in MUTATING,
                      checks, result_step % len(steps), tuple(cleanup))


def _coordinate(params, name, limit):
    value = params.get(name)
    # bool is an int subclass; a JSON true must not become a coordinate.
    if type(value) is not int or not 0 <= value < limit:
        raise _bad(f"{name} must be an integer from 0 to {limit - 1}")
    return str(value)


def _duration(params):
    value = params.get("duration_ms", 300)
    if type(value) is not int or not 0 <= value <= MAX_DURATION_MS:
        raise _bad(f"duration_ms must be an integer from 0 to {MAX_DURATION_MS}")
    return str(value)


def _screen(device):
    if type(device.width) is not int or type(device.height) is not int or device.width < 1 or device.height < 1:
        raise PoolError(500, "unknown_screen", "the device's screen size is not known yet")
    return device.width, device.height


def input_text_chunks(text):
    """Split ASCII text into ``input text`` arguments that type exactly ``text``.

    ``input text`` turns every ``%s`` into a space and has no escape for a
    literal ``%s``. Spaces become ``%s``, and a literal ``%`` followed by a
    literal ``s`` is split across two calls. Each call starts with a fresh
    escape state. Chunks are also capped at TEXT_CHUNK characters.
    """
    chunks, current, previous = [], [], ""
    for ch in text:
        if (ch == "s" and previous == "%") or len(current) >= TEXT_CHUNK:
            chunks.append("".join(current))
            current = []
        current.append("%s" if ch == " " else ch)
        previous = ch
    chunks.append("".join(current))
    return chunks


def _type(device, params):
    text = params.get("text")
    if not isinstance(text, str) or not 1 <= len(text) <= MAX_TEXT_LENGTH:
        raise _bad(f"text must be 1 to {MAX_TEXT_LENGTH} characters")
    if any(ch < " " or ch == "\x7f" or 0xD800 <= ord(ch) <= 0xDFFF for ch in text):
        raise _bad("text must not contain control characters; use key for enter or tab")
    if all(ch <= "~" for ch in text):
        steps = [_device(device, "shell", "input", "text", shlex.quote(chunk)) for chunk in input_text_chunks(text)]
        return _plan("type", steps)
    if not device.unicode_ime:
        raise _bad("non-ASCII text needs the ADBKeyBoard input method on this phone", "unicode_needs_ime")
    encoded = base64.b64encode(text.encode("utf-8")).decode("ascii")
    # Check the IME is still the active one first: am broadcast reports success even with no receiver.
    return _plan("type", [
        _device(device, "shell", "settings", "get", "secure", "default_input_method"),
        _device(device, "shell", "am", "broadcast", "-a", "ADB_INPUT_B64", "--es", "msg", encoded),
    ], checks=[("ime_active",), ("broadcast",)])


def _open_url(device, params):
    url = params.get("url")
    if not isinstance(url, str) or not 1 <= len(url) <= MAX_URL_LENGTH:
        raise _bad(f"url must be 1 to {MAX_URL_LENGTH} characters")
    if not url.lower().startswith(("http://", "https://")):
        raise _bad("url must be http or https")
    if not all("!" <= ch <= "~" for ch in url):
        raise _bad("url must be printable ASCII without spaces; percent-encode the rest")
    return _plan("open_url", [_device(device, "shell", "am", "start", "-a", "android.intent.action.VIEW",
                                      "-d", shlex.quote(url))], checks=[("am_start",)])


def _package(params):
    package = params.get("package")
    if not isinstance(package, str) or len(package) > MAX_PACKAGE_LENGTH or not PACKAGE_PATTERN.fullmatch(package):
        raise _bad("package must be an Android package name such as com.example.app")
    return package


def resolve_apk(apk_root, path):
    """Return (resolved path, size) when ``path`` is an .apk file inside ``apk_root``; refuse anything else.

    Mirrors PoolService.resolve_seed: symlinks and ``..`` are resolved first,
    so nothing outside the root can be reached through them. A missing path
    and a path outside the root get the same 404, so the answer says nothing
    about which host files exist.
    """
    if apk_root is None:
        raise PoolError(503, "apk_root_unset", "this pool has no APK root configured")
    if not isinstance(path, str) or not path:
        raise _bad("path must be a file path")
    root = Path(apk_root).resolve()
    try:
        candidate = Path(path).resolve(strict=True)
    except (OSError, RuntimeError, ValueError):
        candidate = None
    if candidate is None or (candidate != root and not candidate.is_relative_to(root)):
        raise PoolError(404, "apk_not_found", "no such APK inside the APK root")
    if not candidate.is_file() or candidate.suffix.lower() != ".apk":
        raise _bad("path must be an .apk file", "invalid_apk")
    size = candidate.stat().st_size
    if not 0 < size <= MAX_APK_BYTES:
        raise PoolError(413, "apk_too_large", f"APK must be 1 byte to {MAX_APK_BYTES} bytes")
    return candidate, size


def _install_apk(device, params):
    candidate, size = resolve_apk(device.apk_root, params.get("path"))
    # Streamed over stdin into the package manager: no temporary file anywhere.
    step = _device(device, "exec-in", "cmd", "package", "install", "-r", "-t", "-S", str(size))
    return _plan("install_apk", [step], "install", SMALL_OUTPUT_BYTES, INSTALL_TIMEOUT, str(candidate))


def build_plan(device, action, params=None):
    """The exact plan for ``action``; any parameter outside the allow-list is a 400."""
    if params is None:
        params = {}
    if not isinstance(params, dict):
        raise _bad("parameters must be an object")
    if action == "tap":
        width, height = _screen(device)
        x, y = _coordinate(params, "x", width), _coordinate(params, "y", height)
        return _plan("tap", [_device(device, "shell", "input", "tap", x, y)])
    if action == "swipe":
        width, height = _screen(device)
        points = [_coordinate(params, name, width if name[0] == "x" else height) for name in ("x1", "y1", "x2", "y2")]
        return _plan("swipe", [_device(device, "shell", "input", "swipe", *points, _duration(params))])
    if action == "type":
        return _type(device, params)
    if action == "key":
        key = params.get("key")
        if not isinstance(key, str) or key not in KEYCODES:
            raise _bad("key must be one of " + ", ".join(sorted(KEYCODES)))
        return _plan("key", [_device(device, "shell", "input", "keyevent", KEYCODES[key])])
    if action == "screenshot":
        return _plan("screenshot", [_device(device, "exec-out", "screencap", "-p")], "png",
                     SCREENSHOT_MAX_BYTES, CAPTURE_TIMEOUT)
    if action == "install_apk":
        return _install_apk(device, params)
    if action == "open_url":
        return _open_url(device, params)
    if action == "launch":
        package = _package(params)
        return _plan("launch", [_device(device, "shell", "monkey", "-p", package,
                                        "-c", "android.intent.category.LAUNCHER", "1")], checks=[("monkey",)])
    if action == "list_packages":
        third_party = params.get("third_party", False)
        if type(third_party) is not bool:
            raise _bad("third_party must be true or false")
        args = ["pm", "list", "packages", *(["-3"] if third_party else [])]
        return _plan("list_packages", [_device(device, "shell", *args)], "packages", PACKAGES_MAX_BYTES, CAPTURE_TIMEOUT)
    if action == "ui_dump":
        # A fresh path per call: a failed dump can never return an older
        # screen, and concurrent calls on one phone cannot collide.
        path = f"{UI_DUMP_DIR}/ocean-ui-{secrets.token_hex(8)}.xml"
        return _plan("ui_dump", [
            _device(device, "shell", "uiautomator", "dump", path),
            _device(device, "exec-out", "cat", path),
        ], "xml", UI_DUMP_MAX_BYTES, CAPTURE_TIMEOUT, checks=[("dumped", path)],
            cleanup=[_device(device, "shell", "rm", "-f", path)])
    if action == "screen_size":
        return _plan("screen_size", [_device(device, "shell", "wm", "size")], "screen")
    raise _bad("unknown action; allowed: " + ", ".join(ACTIONS))


def _check(plan, check, data):
    """Refuse a step whose output shows the device did not do what was asked (exit 0 is not enough)."""
    text = data.decode("utf-8", errors="replace")
    name = check[0]
    if name == "am_start":
        # am start prints "Error: Activity not started, unable to resolve Intent ..." and may still exit 0.
        if any(line.startswith("Error") for line in text.splitlines()) or "Exception" in text:
            raise PoolError(422, "open_url_failed", "no app on the phone opened the URL")
    elif name == "monkey":
        if "Events injected: 1" not in text:
            raise PoolError(422, "launch_failed", "package is not installed or has no launcher activity")
    elif name == "ime_active":
        if text.strip() != UNICODE_IME:
            raise PoolError(409, "unicode_ime_inactive", "ADBKeyBoard is not the active input method")
    elif name == "broadcast":
        if "Broadcast completed" not in text:
            raise PoolError(502, "action_failed", "the text broadcast was not delivered")
    elif name == "dumped":
        if f"dumped to: {check[1]}" not in text:
            raise PoolError(502, "ui_dump_failed", "uiautomator could not dump the screen")
    else:
        raise PoolError(500, "unknown_check", name)


def parse_output(plan, outputs):
    """Check every step's stdout, then turn the result step's into the action's result; bad output is refused."""
    if len(outputs) != len(plan.steps):
        raise PoolError(502, "action_failed", f"{plan.action} did not run every step")
    for check, data in zip(plan.checks, outputs):
        if check is not None:
            _check(plan, check, data)
    data = outputs[plan.result_step]
    if len(data) > plan.max_output_bytes:
        raise PoolError(502, "output_too_large", f"{plan.action} output exceeded {plan.max_output_bytes} bytes")
    if plan.output == "none":
        return None
    if plan.output == "png":
        if not data.startswith(PNG_MAGIC):
            raise PoolError(502, "bad_output", "screenshot is not a PNG")
        return data
    text = data.decode("utf-8", errors="replace")
    if plan.output == "xml":
        start = text.find("<?xml")
        end = text.rfind(">")
        if start < 0 or end < start:
            raise PoolError(502, "bad_output", "UI dump is not XML")
        return text[start:end + 1]
    if plan.output == "packages":
        names = [line[len("package:"):].strip() for line in text.splitlines() if line.startswith("package:")]
        return sorted(name for name in names if PACKAGE_PATTERN.fullmatch(name))
    if plan.output == "screen":
        sizes = {kind: (int(w), int(h)) for kind, w, h in SIZE_LINE.findall(text)}
        size = sizes.get("Override") or sizes.get("Physical")
        if size is None:
            raise PoolError(502, "bad_output", "wm size reported no screen size")
        return {"width": size[0], "height": size[1]}
    if plan.output == "install":
        if text.strip().startswith("Success"):
            return {"installed": True}
        failure = INSTALL_FAILURE.search(text)
        raise PoolError(422, "install_failed", failure.group(1) if failure else "package manager refused the APK")
    raise PoolError(500, "unknown_output", plan.output)
