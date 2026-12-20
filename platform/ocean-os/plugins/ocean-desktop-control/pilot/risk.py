"""Deterministic risk gate.

Every action is classified before it runs from the action kind, the target's
role and label, the app and window, the keys involved and the text to be typed.
The planner's own `risk` can raise the tier, never lower it. Some actions are
refused outright: typing into a secure field and answering a system permission
prompt."""

import os
import re
from typing import Any, Dict, List, Optional, Tuple
from urllib.parse import unquote, urlsplit

from .observe import (DIALOG_SUBROLES, WINDOW_BUTTON_SUBROLES, Candidate, Observation, one_line,
                      short_role)

ORDER = {"low": 0, "medium": 1, "high": 2}


def _rx(words):
    return re.compile(r"(?<![a-z])(?:" + "|".join(words) + r")(?![a-z])", re.I)


HIGH_LABEL = [
    ("sends or posts to other people", _rx([
        r"send", r"send now", r"send message", r"post", r"publish", r"tweet", r"submit",
        r"share now", r"share with", r"share to", r"comment", r"broadcast", r"invite"])),
    ("deletes permanently", _rx([
        r"delete", r"delete permanently", r"permanently delete", r"delete forever",
        r"delete immediately", r"empty trash", r"empty bin", r"empty", r"erase", r"wipe",
        r"destroy", r"remove permanently", r"shred"])),
    ("pays, buys, orders or transfers", _rx([
        r"pay", r"payment", r"payments", r"paying", r"pay now", r"buy", r"buy now", r"purchase",
        r"purchases", r"(?<!sort )order", r"place order", r"order now", r"checkout", r"check out",
        r"transfer", r"donate", r"subscribe", r"confirm payment", r"book now", r"rent now",
        r"place bid", r"redeem"])),
    ("grants a permission", _rx([
        r"allow", r"always allow", r"grant", r"authori[sz]e", r"trust", r"approve",
        r"give access", r"enable access", r"accept"])),
    ("installs, erases or formats", _rx([
        r"install", r"uninstall", r"format (?:disk|drive|volume)", r"reformat", r"partition",
        r"factory reset",
        r"reset all", r"restore from backup", r"update now", r"upgrade now"])),
    ("touches credentials", _rx([
        r"sign in", r"log in", r"login", r"sign up", r"create account", r"save password",
        r"change password", r"reset password", r"2fa", r"verify"])),
]
MEDIUM_LABEL = [
    ("moves to trash", _rx([r"move to trash", r"move to bin", r"trash", r"bin", r"remove", r"archive"])),
    ("overwrites or replaces", _rx([r"overwrite", r"save over", r"keep both"])),
    ("discards changes", _rx([r"don'?t save", r"do not save", r"discard", r"discard changes",
                              r"revert", r"delete draft", r"close without saving"])),
    ("quits or signs out", _rx([r"quit", r"force quit", r"sign out", r"log out", r"logout",
                                r"restart", r"shut down", r"turn off"])),
    ("submits or confirms", _rx([r"confirm", r"apply"])),
]
# "Share" opens a menu or a sheet nearly everywhere; as a plain button it gets
# a short notice, and inside a dialog it is the step that shares (high).
SHARE_LABEL = _rx([r"share"])
# "Replace" in a find bar is an ordinary, undoable edit. In a dialog it
# overwrites a file.
DIALOG_MEDIUM = ("overwrites or replaces", _rx([r"replace"]))
# Controls that only open a menu of further choices: what is chosen from the
# menu is rated, not the opening of it ("Format", "Share", "File").
MENU_OPENERS = frozenset(["AXMenuBarItem", "AXMenuButton", "AXPopUpButton"])
# Mail apps, where cmd+shift+d sends the message being written.
MAIL_APPS = ("mail", "outlook", "spark", "airmail", "mimestream", "canary", "superhuman",
             "thunderbird", "postbox", "hey")
# Links that only show a panel of the system's own apps.
PANEL_SCHEMES = frozenset(["x-apple.systempreferences"])
# A button whose whole name is one of these words commits to something.
WHOLE_LABEL_HIGH = re.compile(r"^\s*(get|buy|install|order|subscribe|redeem)\s*$", re.I)
# Phrases that make a dialog's default or confirm button consequential.
DIALOG_HIGH = ("can't be undone or erases for good", re.compile(
    r"(permanently|can['\u2019]?t be undone|cannot be undone|can not be undone|"
    r"(?<![a-z])erase|(?<![a-z])payments?(?![a-z])|(?<![a-z])purchase)", re.I))
# Buttons that back out of a dialog; pressing one is never the consequential choice.
CANCEL_LABEL = re.compile(r"^\s*(cancel|no|not now|close)\s*$", re.I)
# A control that sends what is being written ("Send", "Post", "Publish").
SEND_CONTROL = _rx([r"send", r"send now", r"send message", r"post", r"post now", r"publish",
                    r"tweet", r"broadcast"])
SEND_CONTROL_ROLES = frozenset(["AXButton", "AXMenuButton", "AXLink"])
CRED_FIELD = _rx([r"password", r"passcode", r"passphrase", r"pin", r"token", r"secret",
                  r"api key", r"apikey", r"private key", r"credit card", r"card number",
                  r"cvv", r"cvc", r"security code", r"ssn", r"social security",
                  r"routing number", r"account number", r"iban", r"one-time code",
                  r"verification code", r"otp", r"2fa code", r"seed phrase", r"recovery phrase"])
SECRET_TEXT = re.compile(
    r"(sk-[A-Za-z0-9_\-]{16,}|ghp_[A-Za-z0-9]{20,}|gho_[A-Za-z0-9]{20,}|xox[abp]-[A-Za-z0-9\-]{10,}|"
    r"AKIA[0-9A-Z]{16}|-----BEGIN [A-Z ]*PRIVATE KEY-----|\b(?:\d[ -]?){15,16}\b)")
MESSAGE_FIELD = _rx([r"message", r"imessage", r"reply", r"comment", r"chat", r"compose",
                     r"write a message", r"send a message", r"post", r"tweet", r"what's happening",
                     r"what is happening", r"status update"])
TERMINAL_HINTS = ("terminal", "iterm", "warp", "ghostty", "kitty", "alacritty", "wezterm",
                  "hyper", "console", "shell", "tabby", "rio")
# Code editors and IDEs run what is typed into their terminals and consoles.
EDITOR_NAMES = frozenset(["code", "cursor", "zed", "nova", "fleet", "code - insiders"])
EDITOR_HINTS = ("visual studio code", "vscodium", "xcode", "sublime text", "intellij", "pycharm",
                "webstorm", "goland", "clion", "rider", "rubymine", "phpstorm", "datagrip",
                "android studio", "jetbrains", "appcode", "rustrover")
EDITOR_BUNDLES = ("com.microsoft.vscode", "com.vscodium", "com.todesktop.230313mzl4w4u92",
                  "dev.zed.", "com.jetbrains.", "com.apple.dt.xcode", "com.sublimetext.",
                  "com.panic.nova", "com.google.android.studio")
SHELL_WORDS = _rx([r"terminal", r"shell", r"console", r"zsh", r"bash", r"fish shell", r"tty"])
# Apps where cmd+r runs a script or a program.
SCRIPT_APPS = ("script editor", "scripteditor", "automator", "shortcuts", "com.apple.scripteditor",
               "com.apple.automator", "com.apple.shortcuts")
SETTINGS_HINT = _rx([r"settings", r"preferences", r"system settings", r"system preferences",
                     r"options", r"privacy", r"security"])
SETTING_ROLES = frozenset(["AXCheckBox", "AXSwitch", "AXToggle", "AXPopUpButton", "AXRadioButton",
                           "AXSlider", "AXMenuItem", "AXSegmentedControl"])
# Rows, cells, text and fields show content (a file called "Order form.pdf",
# a mail titled "Send me the deck"): selecting one is an ordinary step, so the
# word lists for buttons do not apply to them.
CONTENT_ROLES = frozenset(["AXRow", "AXOutlineRow", "AXCell", "AXStaticText", "AXHeading",
                           "AXTextField", "AXTextArea", "AXSearchField", "AXComboBox", "AXImage",
                           "AXList", "AXTable", "AXOutline", "AXScrollArea", "AXWebArea"])
BUTTON_ROLES = frozenset(["AXButton", "AXMenuButton", "AXRadioButton", "AXCheckBox", "AXLink",
                          "AXPopUpButton"])
PERMISSION_APPS = ("securityagent", "universalaccessauthwarn", "coreservicesuiagent",
                   "com.apple.tcc", "tccd", "authorizationhost", "systemuiserver.permission")
PERMISSION_TEXT = re.compile(
    r"(would like to (access|control|record|receive|use|find|connect)|wants to (access|use|make changes|"
    r"control)|is trying to|to allow this|enter your password to allow|grant access|"
    r"accessibility access|screen recording|full disk access|allow .* to (access|control|record))", re.I)
EDITED_WINDOW = re.compile(r"(edited|unsaved|modified|\u2022|\*$)", re.I)
# Files that install, run code or open something else when opened.
RISKY_EXT = re.compile(r"\.(pkg|mpkg|dmg|command|sh|tool|scpt|scptd|applescript|workflow|action|"
                       r"terminal|webloc|inetloc|fileloc|url|shortcut|jar)$", re.I)
RISKY_NAME = re.compile(r"\.(app|pkg|mpkg|dmg|command|sh|tool|scpt|scptd|applescript|workflow|action|"
                        r"terminal|webloc|inetloc|fileloc|url|shortcut|jar)(?![a-z0-9])", re.I)
APP_DIRS = ("/Applications", "/System/Applications", "/System/Library/CoreServices")
URL_RE = re.compile(r"^([A-Za-z][A-Za-z0-9+.\-]*):(\S*)$")
MESSAGE_SCHEMES = frozenset(["mailto", "sms", "tel", "facetime", "facetime-audio", "imessage",
                             "messages"])

RETURN_KEYS = frozenset(["return", "enter", "kp_enter", "keypad_enter", "numpad_enter"])
# Keys that only move around: a follow-up that is one of these needs no fresh look.
NAV_KEYS = frozenset(["up", "down", "left", "right", "tab", "escape", "home", "end", "pageup",
                      "pagedown", "page_up", "page_down"])
_MOD_ORDER = {"ctrl": 0, "alt": 1, "shift": 2, "cmd": 3}


def canon_combo(combo: str) -> str:
    parts = [p for p in (combo or "").lower().split("+") if p]
    if not parts:
        return ""
    key = parts[-1]
    mods = sorted(set(m for m in parts[:-1] if m != "fn"), key=lambda m: _MOD_ORDER.get(m, 9))
    return "+".join(mods + [key])


def _combos(*xs):
    return frozenset(canon_combo(x) for x in xs)


# cmd/ctrl shortcuts that only edit, navigate, show or open a panel. Every
# other cmd/ctrl combination is at least medium ("unrecognised shortcut").
SAFE_COMBOS = _combos(
    # clipboard, undo, selection, find
    "cmd+c", "cmd+x", "cmd+v", "cmd+shift+v", "cmd+alt+shift+v", "cmd+z", "cmd+shift+z", "cmd+y",
    "cmd+a", "cmd+shift+a", "cmd+f", "cmd+g", "cmd+shift+g", "cmd+alt+f", "cmd+shift+f",
    # new, open, save, save as, print dialog, close window (edited windows: see below)
    "cmd+n", "cmd+shift+n", "cmd+alt+n", "cmd+o", "cmd+s", "cmd+shift+s", "cmd+alt+shift+s",
    "cmd+p", "cmd+w", "cmd+shift+w", "cmd+alt+w", "cmd+t", "cmd+shift+t",
    # tabs, windows, apps
    "cmd+`", "cmd+shift+`", "ctrl+tab", "ctrl+shift+tab", "cmd+shift+[", "cmd+shift+]",
    "cmd+1", "cmd+2", "cmd+3", "cmd+4", "cmd+5", "cmd+6", "cmd+7", "cmd+8", "cmd+9", "cmd+tab",
    "cmd+shift+tab", "cmd+alt+1", "cmd+alt+2", "cmd+alt+3", "cmd+alt+4",
    # navigation and selection by keyboard
    "cmd+[", "cmd+]", "cmd+up", "cmd+down", "cmd+left", "cmd+right", "cmd+shift+up",
    "cmd+shift+down", "cmd+shift+left", "cmd+shift+right", "cmd+home", "cmd+end", "cmd+l",
    "ctrl+a", "ctrl+e", "ctrl+f", "ctrl+b", "ctrl+n", "ctrl+p", "ctrl+up", "ctrl+down",
    "ctrl+left", "ctrl+right", "alt+cmd+left", "alt+cmd+right",
    "cmd+shift+h", "cmd+shift+o", "cmd+alt+l", "cmd+shift+u", "cmd+shift+c", "cmd+shift+r",
    "cmd+shift+i", "cmd+shift+k",
    # view and zoom
    "cmd+=", "cmd+-", "cmd+0", "cmd+shift+=", "cmd+shift+-", "cmd+j", "cmd+alt+s", "cmd+alt+t",
    "cmd+alt+p", "cmd+/", "cmd+shift+.", "ctrl+cmd+f", "cmd+alt+i", "cmd+shift+l",
    # text formatting
    "cmd+b", "cmd+i", "cmd+u", "cmd+k", "cmd+alt+c", "cmd+alt+v", "cmd+shift+;", "cmd+;",
    "cmd+alt+[", "cmd+alt+]", "cmd+shift+\\", "cmd+\\",
    # system panels: spotlight, minimise, hide, settings, help
    "cmd+space", "ctrl+space", "cmd+m", "cmd+alt+m", "cmd+h", "cmd+alt+h", "cmd+,", "cmd+shift+/",
    "cmd+.", "ctrl+cmd+space", "cmd+shift+3", "cmd+shift+4", "cmd+shift+5", "cmd+alt+d",
    # ordinary in most apps; the apps where they send or run something are
    # handled before this list is consulted (APP_SHORTCUTS below)
    "cmd+r", "cmd+d", "cmd+e", "cmd+shift+d", "cmd+shift+e",
)


def _combo_parts(combo: str):
    parts = (combo or "").lower().split("+")
    return parts[-1], set(p for p in parts[:-1] if p and p != "fn")


def is_return_combo(combo: str) -> bool:
    key, mods = _combo_parts(combo)
    if key in RETURN_KEYS:
        return True
    return mods == {"ctrl"} and key in ("m", "j")


def is_nav_combo(combo: str) -> bool:
    """Moves the selection or the caret and nothing else: arrows, tab,
    escape, home/end/page keys, and plain letters or digits without cmd or
    ctrl (for type-to-select)."""
    key, mods = _combo_parts(combo)
    if mods & {"cmd", "ctrl"}:
        return False
    if key in NAV_KEYS:
        return True
    return len(key) == 1 and key.isalnum()


# Send (and send again) in mail apps.
MAIL_SEND_COMBOS = _combos("cmd+shift+d", "cmd+shift+e")


class Verdict(object):
    __slots__ = ("tier", "reasons", "refuse")

    def __init__(self, tier="low", reasons=None, refuse=None):
        self.tier = tier
        self.reasons = reasons or []   # type: List[str]
        self.refuse = refuse           # type: Optional[str]

    def raise_to(self, tier: str, reason: str):
        if ORDER[tier] > ORDER[self.tier]:
            self.tier = tier
        if reason and reason not in self.reasons:
            self.reasons.append(reason)

    def __repr__(self):
        return "Verdict(%s, %s, refuse=%s)" % (self.tier, self.reasons, self.refuse)


def _app_text(ob: Optional[Observation]) -> str:
    if ob is None:
        return ""
    return ("%s %s" % (ob.app.get("name") or "", ob.app.get("bundle_id") or "")).lower()


def is_code_editor(ob: Optional[Observation]) -> bool:
    if ob is None:
        return False
    name = (ob.app.get("name") or "").strip().lower()
    bundle = (ob.app.get("bundle_id") or "").strip().lower()
    if name in EDITOR_NAMES:
        return True
    if any(h in name for h in EDITOR_HINTS):
        return True
    return any(bundle.startswith(b) for b in EDITOR_BUNDLES)


def is_terminal(ob: Optional[Observation], cand: Optional[Candidate] = None) -> bool:
    """Whether what is typed here can run as a command: a terminal app, a code
    editor or IDE, or a focused element or window that calls itself a
    terminal, shell or console."""
    if ob is None:
        return False
    if any(h in _app_text(ob) for h in TERMINAL_HINTS) or is_code_editor(ob):
        return True
    texts = [ob.window.get("title") or "", ob.window.get("role") or "", ob.window.get("subrole") or ""]
    for c in (cand, ob.focused()):
        if c is not None:
            texts += [c.role or "", c.subrole or "", c.label or ""]
    return bool(SHELL_WORDS.search(" | ".join(texts)))


def is_permission_prompt(ob: Optional[Observation]) -> bool:
    if ob is None:
        return False
    s = _app_text(ob)
    if any(h in s for h in PERMISSION_APPS):
        return True
    texts = [ob.window.get("title") or ""]
    texts += [c.label for c in ob.candidates[:60] if c.label]
    texts += [c.value for c in ob.candidates[:60] if c.value]
    return bool(PERMISSION_TEXT.search(" \n ".join(texts)))


def send_control(ob: Optional[Observation]) -> Optional[Candidate]:
    """An enabled Send / Post / Publish control on screen, if any."""
    if ob is None:
        return None
    for c in ob.candidates:
        if c.role in SEND_CONTROL_ROLES and c.enabled and c.label and SEND_CONTROL.search(c.label):
            return c
    return None


def dialog_of(ob: Optional[Observation]) -> Optional[Dict[str, Any]]:
    """The sheet, dialog or alert in front: from the snapshot's roles when it
    carries them (observe.dialog_from_snapshot), otherwise from the shape of
    the element list: a small window with static text and one to three
    buttons and nothing else but at most one field or checkbox."""
    if ob is None:
        return None
    if ob.dialog:
        return ob.dialog
    sub = ob.window.get("subrole") if isinstance(ob.window, dict) else None
    buttons, texts, others = [], [], []
    for c in ob.candidates:
        if c.subrole in WINDOW_BUTTON_SUBROLES:
            continue
        if c.role == "AXButton":
            buttons.append(c)
        elif c.role in ("AXStaticText", "AXHeading"):
            texts.append(c)
        else:
            others.append(c)
    shaped = 1 <= len(buttons) <= 3 and bool(texts) and len(others) <= 1 and \
        all(o.role in ("AXTextField", "AXSecureTextField", "AXCheckBox", "AXImage") for o in others)
    wf = ob.window.get("frame") if isinstance(ob.window, dict) else None
    small = not (isinstance(wf, (list, tuple)) and len(wf) == 4 and (wf[2] > 800 or wf[3] > 600))
    if not (sub in DIALOG_SUBROLES or (shaped and small)):
        return None
    parts = [ob.window.get("title") or ""] if isinstance(ob.window, dict) else []
    for c in texts + buttons:
        t = c.label or c.value or ""
        if t and t not in parts:
            parts.append(t)
    return {"text": " | ".join(p for p in parts if p), "ids": set(c.id for c in ob.candidates),
            "whole": True}


def _rate_text(v: Verdict, text: str, why: str) -> None:
    for reason, rx in HIGH_LABEL:
        if rx.search(text):
            v.raise_to("high", "%s: %s" % (why, reason))
    reason, rx = DIALOG_HIGH
    if rx.search(text):
        v.raise_to("high", "%s: %s" % (why, reason))
    if v.tier != "high":
        for reason, rx in MEDIUM_LABEL + [DIALOG_MEDIUM]:
            if rx.search(text):
                v.raise_to("medium", "%s: %s" % (why, reason))


def is_mail_app(ob: Optional[Observation]) -> bool:
    if ob is None:
        return False
    name = (ob.app.get("name") or "").strip().lower()
    bundle = (ob.app.get("bundle_id") or "").strip().lower()
    words = set(re.split(r"[^a-z]+", name)) | set(re.split(r"[^a-z]+", bundle))
    return any(m in words for m in MAIL_APPS)


def _in_dialog(dlg: Dict[str, Any], cand: Optional[Candidate]) -> bool:
    if cand is None or cand.role not in BUTTON_ROLES:
        return False
    return bool(dlg.get("whole") or cand.in_dialog or cand.id in (dlg.get("ids") or ()))


def _labels(c: Optional[Candidate]) -> str:
    if c is None:
        return ""
    return " ".join(x for x in (c.label, c.value if c.role not in ("AXTextField", "AXTextArea") else "") if x)


def normalise_target(name: str) -> str:
    """Model text for `open` / `activate` as the pilot will use it: a URL is
    left as is; a path is made absolute (``~`` expanded), with no ``..``
    segments and no trailing slash; an app name or bundle id is trimmed.
    Raises ValueError for a relative path or a name with ``/`` or ``..``."""
    s = (name or "").strip()
    if URL_RE.match(s) and not s.startswith("/"):
        return s
    if s.startswith("/") or s.startswith("~"):
        p = os.path.normpath(os.path.expanduser(s))
        if not p.startswith("/") or "/../" in p + "/" or p.startswith("//"):
            raise ValueError("not an absolute path")
        return p.rstrip("/") or "/"
    if "/" in s or ".." in s or "\\" in s:
        raise ValueError("an app name cannot contain '/' or '..'; give an absolute path")
    return s


def _app_dirs() -> Tuple[str, ...]:
    return APP_DIRS + (os.path.expanduser("~/Applications"),)


def classify_open(target: str, v: Verdict) -> None:
    """open and activate: what the target is decides the tier."""
    try:
        s = normalise_target(target)
    except ValueError:
        v.raise_to("high", "not a plain app name or absolute path")
        return
    m = URL_RE.match(s) if not s.startswith("/") else None
    if m:
        scheme = m.group(1).lower()
        if scheme in ("http", "https"):
            u = urlsplit(s)
            if len(u.query) + len(u.fragment) > 6:
                v.raise_to("medium", "may send data in the address")
            return
        if scheme == "file":
            path = unquote(urlsplit(s).path or "")
            if path:
                _classify_path(os.path.normpath(path).rstrip("/") or "/", v)
            return
        if scheme in PANEL_SCHEMES:
            return
        if scheme in MESSAGE_SCHEMES and ("?" in s or re.search(r"body=", s, re.I)):
            v.raise_to("high", "opens a message ready to send")
            return
        v.raise_to("medium", "opens a %s: link in another app" % scheme)
        return
    if s.startswith("/"):
        _classify_path(s, v)
        return
    if RISKY_EXT.search(s):
        v.raise_to("high", "installs or runs software")


def _classify_path(p: str, v: Verdict) -> None:
    if RISKY_EXT.search(p):
        v.raise_to("high", "installs or runs software")
    low = p.lower()
    if low.endswith(".app") or ".app/" in low:
        app = p[: low.index(".app") + 4]
        if not any(app.startswith(d + "/") for d in _app_dirs()):
            v.raise_to("high", "opens an app from outside the Applications folders")
        elif ".app/" in low:
            v.raise_to("high", "opens a file inside an app bundle")


def classify(a, cand: Optional[Candidate], ob: Optional[Observation]) -> Verdict:
    """`a` is an actions.Action; `cand` the grounded element (or None)."""
    v = Verdict()
    do = a.do
    focused = ob.focused() if ob is not None else None
    if do in ("done", "ask", "wait"):
        return _model_raise(v, a)

    # never answer a system permission prompt
    if do not in ("open", "activate", "wait", "scroll") and is_permission_prompt(ob):
        v.refuse = "a system permission prompt is on screen; only you can answer it"
        v.raise_to("high", "system permission prompt")
        return v

    dlg = dialog_of(ob)
    send_ctl = send_control(ob)

    if do in ("press", "click", "double_click", "right_click"):
        lab = _labels(cand)
        opener = cand is not None and cand.role in MENU_OPENERS
        if lab and do != "right_click" and not opener and \
                (cand is None or cand.role not in CONTENT_ROLES):
            _rate_label(v, cand, lab)
            if SHARE_LABEL.search(lab):
                if dlg and _in_dialog(dlg, cand):
                    v.raise_to("high", "shares with other people")
                else:
                    v.raise_to("medium", "may share with other people")
        if do == "double_click" and cand is not None and cand.role in CONTENT_ROLES and \
                RISKY_NAME.search(cand.label or ""):
            v.raise_to("high", "opens a file that installs or runs software")
        if cand is not None and cand.role in SETTING_ROLES and ob is not None and SETTINGS_HINT.search(
                "%s %s" % (ob.app.get("name") or "", ob.window.get("title") or "")):
            v.raise_to("medium", "changes a setting")
        if cand is not None and re.search(r"close", cand.label or "", re.I) and ob is not None \
                and EDITED_WINDOW.search(ob.window.get("title") or ""):
            v.raise_to("medium", "closes a window with unsaved changes")
        if dlg and do != "right_click" and _in_dialog(dlg, cand) and \
                not CANCEL_LABEL.match(cand.label or ""):
            _rate_text(v, dlg["text"], "answers a dialog")

    elif do == "type":
        field = cand or focused
        if field is not None and field.secure:
            v.refuse = "that is a secure (password) field; I never type into those"
            v.raise_to("high", "secure field")
            return v
        flab = _labels(field) if field is not None else ""
        text = a.text or ""
        if flab and CRED_FIELD.search(flab):
            v.raise_to("high", "touches credentials")
        if SECRET_TEXT.search(text):
            v.raise_to("high", "text looks like a credential")
        shell = is_terminal(ob, field)
        if "\n" in text or "\r" in text:
            if shell:
                v.raise_to("high", "runs a shell command")
            elif flab and MESSAGE_FIELD.search(flab):
                v.raise_to("high", "sends a message")
            elif send_ctl is not None:
                v.raise_to("high", "may send (a %s control is on screen)" % (send_ctl.label or "send")[:30])
            if dlg:
                _rate_text(v, dlg["text"], "answers a dialog")
        if shell and re.search(r"\b(sudo|rm|curl|dd|mkfs|diskutil|chmod|chown)\b", text):
            v.raise_to("medium", "shell command text")

    elif do == "key":
        combo = a.combo or ""
        key, mods = _combo_parts(combo)
        ret = is_return_combo(combo)
        hard = set() if (mods == {"ctrl"} and key in ("m", "j")) else (mods & {"cmd", "ctrl"})
        canon = canon_combo(combo)
        if ret:
            if is_terminal(ob):
                v.raise_to("high", "runs a shell command")
            if hard:
                v.raise_to("high", "sends or submits")
            if focused is not None and MESSAGE_FIELD.search(_labels(focused) or ""):
                v.raise_to("high", "sends a message")
            if send_ctl is not None:
                v.raise_to("high", "may send (a %s control is on screen)" % (send_ctl.label or "send")[:30])
            if focused is not None and focused.secure:
                v.raise_to("high", "touches credentials")
        elif hard:
            if key == "delete":
                if "alt" in mods or "shift" in mods:
                    v.raise_to("high", "deletes permanently")
                else:
                    v.raise_to("medium", "moves to trash")
            if key == "forward_delete":
                v.raise_to("high", "deletes permanently")
            if "cmd" in mods and key == "q":
                if "shift" in mods:
                    v.raise_to("high", "logs out")
                else:
                    v.raise_to("medium", "quits an app")
            if "cmd" in mods and key == "r" and canon == "cmd+r":
                if is_code_editor(ob) or any(h in _app_text(ob) for h in SCRIPT_APPS):
                    v.raise_to("high", "runs a script or program")
                elif is_terminal(ob):
                    v.raise_to("medium", "unrecognised shortcut")
            if canon in MAIL_SEND_COMBOS and (is_mail_app(ob) or send_ctl is not None):
                v.raise_to("high", "sends a message")
            if canon not in SAFE_COMBOS:
                if send_ctl is not None:
                    v.raise_to("high", "may send (a %s control is on screen)" %
                               (send_ctl.label or "send")[:30])
                v.raise_to("medium", "unrecognised shortcut")
            if "cmd" in mods and key == "w" and ob is not None and \
                    EDITED_WINDOW.search(ob.window.get("title") or ""):
                v.raise_to("medium", "closes a window with unsaved changes")
        if dlg and (ret or key == "space" or ("cmd" in mods and len(key) == 1 and key.isalpha())):
            _rate_text(v, dlg["text"], "answers a dialog")

    elif do in ("open", "activate"):
        classify_open(a.app or "", v)

    elif do == "drag":
        if cand is not None and re.search(r"trash|bin", _labels(cand), re.I):
            v.raise_to("medium", "moves to trash")
        if isinstance(a.to, int) and ob is not None and a.to in ob.by_idx:
            if re.search(r"trash|bin", _labels(ob.by_idx[a.to]), re.I):
                v.raise_to("medium", "moves to trash")

    return _model_raise(v, a)


def _rate_label(v: Verdict, cand: Optional[Candidate], lab: str) -> None:
    for reason, rx in HIGH_LABEL:
        if rx.search(lab):
            v.raise_to("high", reason)
    if cand is not None and any(WHOLE_LABEL_HIGH.match(part) for part in (cand.label or "").split(" / ")):
        v.raise_to("high", "pays, buys, orders or installs")
    if v.tier != "high":
        for reason, rx in MEDIUM_LABEL:
            if rx.search(lab):
                v.raise_to("medium", reason)


def _model_raise(v: Verdict, a) -> Verdict:
    r = getattr(a, "risk", None)
    if r in ORDER and ORDER[r] > ORDER[v.tier]:
        v.raise_to(r, "planner marked it %s" % r)
    return v


def review_text(a, cand: Optional[Candidate], ob: Optional[Observation], v: Verdict) -> Tuple[str, str]:
    what = a.describe(ob)
    where = ""
    if ob is not None:
        where = " in %s" % (one_line(ob.app.get("name"), 80) or "the frontmost app")
    title = one_line(a.summary or what, 120)
    detail = "%s%s. Why this needs you: %s." % (what, where, ", ".join(v.reasons) or v.tier)
    if cand is not None and cand.role:
        detail += " Target: %s \"%s\"." % (short_role(cand.role), one_line(cand.label, 60))
    return title, one_line(detail, 400)
