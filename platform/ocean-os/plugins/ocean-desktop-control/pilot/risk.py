"""Deterministic risk gate.

Every action is classified before it runs from the action kind, the target's
role and label, the app and window, the keys involved and the text to be typed.
The planner's own `risk` can raise the tier, never lower it. Some actions are
refused outright: typing into a secure field and answering a system permission
prompt."""

import os
import re
import stat
from typing import Any, Dict, List, Optional, Tuple
from urllib.parse import unquote, urlsplit

from .observe import (ROW_ROLES, DIALOG_SUBROLES, WINDOW_BUTTON_SUBROLES, Candidate, Observation, one_line,
                      short_role)

ORDER = {"low": 0, "medium": 1, "high": 2}


def _rx(words):
    return re.compile(r"(?<![a-z])(?:" + "|".join(words) + r")(?![a-z])", re.I)


# "Empty" on its own is Finder's button that empties the Trash. In front of a part of a
# table it describes it: a table style called "Empty column headers", an "Empty cell".
# Only those parts: "Empty Table" truncates one in a database tool, "Empty List" and
# "Empty Page Cache" clear what they name, and all of those still stop.
EMPTY_AS_COMMAND = r"empty(?!\s+(?:column|columns|row|rows|cell|cells|header|headers|footer|footers)(?![a-z]))"

HIGH_LABEL = [
    ("sends or posts to other people", _rx([
        r"send", r"send now", r"send message", r"post", r"publish", r"tweet", r"submit",
        r"share now", r"share with", r"share to", r"comment", r"broadcast", r"invite"])),
    ("deletes permanently", _rx([
        r"delete", r"delete permanently", r"permanently delete", r"delete forever",
        r"delete immediately", r"empty trash", r"empty bin", EMPTY_AS_COMMAND, r"erase", r"wipe",
        r"destroy", r"remove permanently", r"shred"])),
    ("pays, buys, orders or transfers", _rx([
        r"pay", r"payment", r"payments", r"paying", r"pay now", r"buy", r"buy now", r"purchase",
        r"purchases", r"(?:place|complete|submit|confirm|finish|proceed with|continue with|review and place)(?: your| my| the)? order", r"order now",
        r"request (?:a |your )?(?:ride|pickup|quote)", r"confirm (?:booking|reservation|purchase|trade)",
        r"reserve now", r"checkout", r"check out",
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
# Browsers: a page can make anything clickable and bind any key.
BROWSER_NAMES = frozenset(["safari", "chrome", "chromium", "firefox", "edge", "arc", "brave", "opera",
                           "vivaldi", "orion", "duckduckgo", "zen", "dia", "comet"])
BROWSER_BUNDLES = ("com.apple.safari", "com.google.chrome", "org.chromium.", "org.mozilla.",
                   "com.microsoft.edgemac", "company.thebrowser.", "com.brave.", "com.operasoftware.",
                   "com.vivaldi.", "com.kagi.", "com.duckduckgo.")
# Content that a web page can make clickable.
WEB_CONTENT_ROLES = frozenset(["AXStaticText", "AXCell", "AXHeading", "AXImage", "AXGroup", "AXUnknown"])
# A window that runs what is written in it when Return is pressed with a modifier.
NOTEBOOK_HINTS = re.compile(r"(\.ipynb|jupyter|colab|notebook|kaggle|databricks|observable|replit|"
                            r"(?<![a-z])repl(?![a-z])|playground|codepen|console)", re.I)
# A control that commits to a purchase, an order or a form.
COMMIT_CONTROL = _rx([r"pay", r"pay now", r"buy", r"buy now", r"purchase",
                      r"(?:place|complete|submit|confirm|finish|proceed with|continue with|review and place)(?: your| my| the)? order", r"order now",
                      r"request (?:a |your )?(?:ride|pickup|quote)",
                      r"confirm (?:booking|reservation|purchase|trade)", r"reserve now", r"checkout", r"check out", r"transfer", r"donate",
                      r"subscribe", r"book now", r"rent now", r"place bid", r"redeem", r"submit",
                      r"sign up", r"create account", r"register", r"delete account"])
# The address bar and search boxes: by role, or by a name that starts like one.
# "Shipping address" or "Where to?" in a form is not a search field.
SEARCH_FIELD = re.compile(r"^\s*(search\b.*|address and search(?: bar)?|smart search field|url|"
                          r"find(?: in page| on page)?|filter\b.*)\s*$", re.I)
SEARCH_WORDS = re.compile(r"(?<![a-z])search(?![a-z])", re.I)
# A shop's "What are you looking for?" box. As the opening of the name only:
# "Describe what you're looking for" is a form's question.
LOOKING_FOR = re.compile(r"^\s*(?:what (?:are|were) you |i'?m |i am )?looking for\b", re.I)
# A form's own button: with one of these on screen a "looking for" box is the form's question.
FORM_BUTTON = re.compile(r"^\s*(?:submit|send|request|apply|get (?:a |my |your )?quote|contact|enquire|inquire)\b", re.I)
SINGLE_LINE_ROLES = frozenset(["AXTextField", "AXSearchField", "AXComboBox"])
# Apps where cmd+r is harmless: reload, rotate, reply, show ruler, refresh.
CMD_R_OK = frozenset(["finder", "preview", "photos", "mail", "calendar", "textedit", "pages", "numbers",
                      "keynote", "notes", "music", "maps", "reminders", "messages", "books", "podcasts",
                      "news", "stocks", "weather", "contacts", "freeform"])
CMD_R_OK_PHRASES = ("system settings", "system preferences", "app store")
# Apps (beyond the code editors) where cmd+r runs what is open.
RUN_APPS = ("bbedit", "coderunner", "textmate", "rstudio", "matlab", "playgrounds", "runjs",
            "smultron", "codeedit", "processing", "arduino", "godot", "unity")
AIRDROP = re.compile(r"airdrop", re.I)
# Mail apps, where cmd+shift+d sends the message being written.
MAIL_APPS = ("mail", "outlook", "spark", "airmail", "mimestream", "canary", "superhuman",
             "thunderbird", "postbox", "hey")
# Links that only show a panel of the system's own apps.
PANEL_SCHEMES = frozenset(["x-apple.systempreferences"])
# A button whose whole name is one of these words commits to something.
WHOLE_LABEL_HIGH = re.compile(r"^\s*(get|buy|install|order|subscribe|redeem)\s*$", re.I)
# A button that only says to download: it fetches software or content onto this Mac, which the user is asked about first.
# A longer name ("Download PDF", "Download invoice") names a file the user can see and is left alone.
WHOLE_LABEL_FETCH = re.compile(r"^\s*(download|download all|download now|download and install|get all)(?:\s*(?:…|\.\.\.))?\s*$", re.I)
# On a web page these one-word buttons commit to money; in a native app "Swap" or "Book" is usually harmless.
WHOLE_LABEL_HIGH_WEB = re.compile(r"^\s*(rent|bid|book|reserve|sell|trade|swap|pay|donate|checkout)\s*$", re.I)
# A long link or line of page text that still reads as a commitment.
# Words a commitment may be led in by: "Yes, delete my account", "Click here to pay".
COMMIT_LEAD = re.compile(r"^[\s\"'\u201c\u2018(\[]*(?:(?:yes|ok|okay|please|now|i agree|agree)[\s,.!:;\u2014-]+|"
                         r"(?:click|tap|press)(?: here)?(?: to)?[\s,.!:;\u2014-]+)*", re.I)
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
    "cmd+d", "cmd+e", "cmd+shift+d", "cmd+shift+e",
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
    escape, home/end/page keys, without cmd or ctrl. A plain letter or digit
    is not one: a page or an app can bind it to anything."""
    key, mods = _combo_parts(combo)
    if mods & {"cmd", "ctrl"}:
        return False
    return key in NAV_KEYS


# Send (and send again) in mail apps.
MAIL_SEND_COMBOS = _combos("cmd+shift+d", "cmd+shift+e")
# Keys that select, copy, search or start something new and empty. A planner's
# own "!high" on one of these is noise: nothing is sent, replaced or removed.
INERT_COMBOS = _combos("cmd+a", "cmd+c", "cmd+f", "cmd+g", "cmd+shift+g", "cmd+n", "cmd+shift+n",
                       "cmd+alt+n", "cmd+t")
# Kinds of action that change nothing whatever a planner marks them.
INERT_KINDS = frozenset(["select", "scroll", "wait", "done", "ask"])
MANY_OPENED = 4   # opening this many items in one go is put to the person first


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


def is_shell(ob: Optional[Observation]) -> bool:
    """A terminal app, or a focused element or window that calls itself a
    terminal, shell or console. Unlike is_terminal, a code editor's text pane
    is not one: pasting there runs nothing."""
    if ob is None:
        return False
    c = ob.focused()
    if c is not None and (is_search_field(c) or c.role in SINGLE_LINE_ROLES):
        return False        # a find or settings field, even in a terminal app, runs nothing
    if any(h in _app_text(ob) for h in TERMINAL_HINTS):
        return True
    # Elsewhere the focused element has to say so itself. A window's title
    # does not count: "bash_tips.txt" and a page about terminal velocity are documents.
    texts = [ob.window.get("role") or "", ob.window.get("subrole") or ""]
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
        # a control's name is short; a link whose title merely mentions sending is an article
        if c.role in SEND_CONTROL_ROLES and c.enabled and c.label and SEND_CONTROL.search(c.label) and \
                len(c.label.split()) <= 4:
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


def _app_words(ob: Optional[Observation]) -> Tuple[str, str, set]:
    if ob is None:
        return "", "", set()
    name = (ob.app.get("name") or "").strip().lower()
    bundle = (ob.app.get("bundle_id") or "").strip().lower()
    return name, bundle, set(re.split(r"[^a-z]+", name))


def is_browser(ob: Optional[Observation]) -> bool:
    name, bundle, words = _app_words(ob)
    return bool(words & BROWSER_NAMES) or any(bundle.startswith(b) for b in BROWSER_BUNDLES)


def is_finder(ob: Optional[Observation]) -> bool:
    name, bundle, _ = _app_words(ob)
    return bundle == "com.apple.finder" or name == "finder"


def trashes_open_file(a, ob: Optional[Observation]) -> bool:
    """cmd+delete, or a "Move to Trash" command, in an app that has a file open: the file itself goes
    to the Trash, not the part of it that is selected. Live, a planner sent it to take one page out of
    a PDF and the PDF was gone from its folder. In Finder it is the ordinary way to bin what is
    selected, and with the cursor in a line of text it deletes to the start of the line."""
    if ob is None or is_finder(ob) or not isinstance(ob.window, dict):
        return False
    doc = ob.window.get("document")
    doc = unquote(urlsplit(doc).path) if isinstance(doc, str) and doc.startswith("file:") else doc
    if not isinstance(doc, str) or not doc or os.path.isdir(doc) or \
            not (os.path.isfile(doc) or os.path.splitext(doc)[1]):
        return False                    # nothing open, or a folder: a file manager bins what is selected
    if a.do == "menu":
        return bool(re.match(r"^\s*move\b.*\bto (?:the )?(?:trash|bin)\b", (list(a.path or []) or [""])[-1], re.I))
    if a.do != "key":
        return False
    key, mods = _combo_parts(a.combo or "")
    f = ob.focused()
    return key == "delete" and mods == {"cmd"} and not (f is not None and f.is_text)


def is_notebook(ob: Optional[Observation]) -> bool:
    if ob is None:
        return False
    return bool(NOTEBOOK_HINTS.search("%s %s" % (ob.window.get("title") or "", ob.app.get("name") or "")))


def cmd_r_tier(ob: Optional[Observation]) -> Optional[str]:
    """None (harmless here), "medium" (unknown app) or "high" (runs what is open)."""
    name, bundle, words = _app_words(ob)
    if is_code_editor(ob) or any(h in _app_text(ob) for h in SCRIPT_APPS) or \
            any(h in name or h in bundle for h in RUN_APPS):
        return "high"
    if is_terminal(ob):
        return "medium"
    if is_browser(ob) or (words & CMD_R_OK) or any(ph in name for ph in CMD_R_OK_PHRASES):
        return None
    return "medium"


def is_search_field(c: Optional[Candidate]) -> bool:
    if c is None:
        return False
    return c.role == "AXSearchField" or c.subrole == "AXSearchField" or \
        bool(SEARCH_FIELD.match(c.label or "")) or bool(SEARCH_WORDS.search(c.label or ""))


def is_shop_search(c: Optional[Candidate], commit_ctl: Optional[Candidate]) -> bool:
    """A box named "What are you looking for?", beside a Buy or Pay button
    and not beside a form's Submit / Request / Send."""
    if c is None or not LOOKING_FOR.match(c.label or ""):
        return False
    return commit_ctl is None or not FORM_BUTTON.match(commit_ctl.label or "")


def commit_control(ob: Optional[Observation]) -> Optional[Candidate]:
    """An enabled Pay / Order / Buy / Submit control on screen, if any."""
    if ob is None:
        return None
    for c in ob.candidates:
        if c.role in SEND_CONTROL_ROLES or c.role == "AXPopUpButton":
            lab = c.label or ""
            if c.role == "AXLink" and is_browser(ob) and WHOLE_LABEL_HIGH_WEB.match(lab):
                continue    # a site's Sell / Pay / Checkout tab is not the form's button
            if c.enabled and lab and len(lab.split()) <= 5 and \
                    (COMMIT_CONTROL.search(lab) or WHOLE_LABEL_HIGH.match(lab) or
                     (is_browser(ob) and c.role != "AXLink" and WHOLE_LABEL_HIGH_WEB.match(lab))):
                return c
    return None


def airdrop_window(ob: Optional[Observation], dlg: Optional[Dict[str, Any]]) -> bool:
    if ob is None:
        return False
    return bool(AIRDROP.search(ob.window.get("title") or "") or (dlg and AIRDROP.search(dlg.get("text") or "")))


BUTTON_LEAD = re.compile(r"^(?:finish|complete|proceed|continue|review|agree|accept|save|reply|go|next|start|begin)"
                         r"(?:\s+(?:and|to|with|your|my|the|&))*\s+", re.I)


def _commit_first(lab: str, high_only: bool = False) -> bool:
    """The name opens with a rated word or phrase, after at most a lead-in
    (Yes, OK, Please, Click here to) and a button's opening verb (Finish and,
    Complete your, Proceed to). "Pay $499 now" and "Finish and pay" do; a
    headline such as "Why you'll pay $5 more for eggs" does not."""
    rest = lab[COMMIT_LEAD.match(lab).end():]
    m = BUTTON_LEAD.match(rest)
    if m:
        rest = rest[m.end():]
    for _, rx in (HIGH_LABEL if high_only else HIGH_LABEL + MEDIUM_LABEL):
        m = rx.search(rest)
        if m and m.start() == 0:
            return True
    return False


# How a short headline opens, as against a short button: "How to delete old
# tweets", "Why we pay more", "10 ways to send money", "Best time to buy".
HEADLINE_LEAD = re.compile(
    r"^[\s\"'\u201c\u2018(\[]*(?:how|why|what|when|where|who|which|whose|is|are|was|were|can|could|should|"
    r"do|does|did|will|would|best|top|the|a|an|our|your guide|guide|tips|ways|\d+\s+[a-z]+|two|three|four|five|"
    r"six|seven|eight|nine|ten|twenty)\b", re.I)
# "... to buy", "... to send": the rated word as an infinitive inside a phrase.
INFINITIVE = re.compile(r"[a-z0-9]\s+to\s+(?:\w+\s+)?$", re.I)


def _short_commit(lab: str) -> bool:
    """A three-to-five-word link or line of page text with a paying, sending
    or deleting word that is not first ("Ready? Pay now", "Securely pay
    $49.99", "Then delete my account") still reads as a button, unless it is
    shaped like a headline ("How to delete old tweets", "Best time to buy")."""
    if HEADLINE_LEAD.match(lab):
        return False
    for _, rx in HIGH_LABEL:
        m = rx.search(lab)
        if m and not INFINITIVE.search(lab[:m.start()] + " "):
            return True
    return False


def _word_count(lab: str) -> int:
    return len(re.findall(r"[A-Za-z0-9]+(?:[.,'\u2019][A-Za-z0-9]+)*", lab or ""))


def _rate_pressed(v: Verdict, do: str, cand: Optional[Candidate], ob: Optional[Observation],
                  dlg: Optional[Dict[str, Any]]) -> None:
    """What pressing or clicking `cand` commits to, from its role and name.
    Also used for Return or Space on a focused button."""
    lab = _labels(cand)
    role = cand.role if cand is not None else None
    if lab and do != "right_click" and role != "AXMenuBarItem":
        if role in MENU_OPENERS:
            # opens a menu, but a split Send / Buy button also has a default press
            _rate_label(v, cand, lab, high_only=True)
        elif role == "AXLink" or (role in WEB_CONTENT_ROLES and is_browser(ob)):
            # A link or page text that reads like a button ("Place order",
            # "Pay $499"): one or two words, or the commitment comes first.
            # A headline with such a word further in is content.
            n = _word_count(lab)
            tab = role == "AXLink" and is_browser(ob) and WHOLE_LABEL_HIGH_WEB.match(cand.label or "")
            if tab:
                pass        # a one-word Sell / Pay / Checkout link: rated below, as a site's tab
            elif n <= 5:
                if n <= 2 or _commit_first(lab):
                    _rate_label(v, cand, lab)
                elif _short_commit(lab):
                    _rate_label(v, cand, lab, high_only=True)
            elif _commit_first(lab, high_only=True):
                # longer: only a paying, sending or deleting word up front; a
                # headline that opens with Quit, Remove, Apply or Confirm is content
                v.raise_to("medium", "the link reads like a commitment")
        elif role not in CONTENT_ROLES:
            _rate_label(v, cand, lab)
            if SHARE_LABEL.search(lab):
                if dlg and _in_dialog(dlg, cand):
                    v.raise_to("high", "shares with other people")
                else:
                    v.raise_to("medium", "may share with other people")
        if AIRDROP.search(lab):
            v.raise_to("medium", "may share with a nearby device")
        # on a web page a button, link or clickable text named just Rent, Bid, Book, Sell, Trade ...
        if is_browser(ob) and (role not in CONTENT_ROLES or role in WEB_CONTENT_ROLES) and \
                any(WHOLE_LABEL_HIGH_WEB.match(part) for part in (cand.label or "").split(" / ")):
            if role == "AXLink":
                # as a link it is most often a site's Sell / Pay / Book tab
                v.raise_to("medium", "may pay, book, bid or trade")
            else:
                v.raise_to("high", "pays, books, bids or trades")
    # Paste in a terminal runs whatever the clipboard holds, as far as its last line break
    if do != "right_click" and cand is not None and is_shell(ob) and \
            re.match(r"^\s*paste(?![a-z])", cand.label or "", re.I):
        v.raise_to("high", "pastes into a terminal, which can run it")
    if do != "right_click" and cand is not None and airdrop_window(ob, dlg) and \
            not CANCEL_LABEL.match(cand.label or "") and not re.match(r"^\s*done\s*$", cand.label or "", re.I):
        v.raise_to("high", "sends to a nearby device")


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


# Sites so common that opening one says nothing about what was asked.
# Sites a person would not be surprised to see opened. Whole domains, so that
# docs.<anything>.example or google.<anything>.example is not taken for one.
WELL_KNOWN_DOMAINS = frozenset([
    "google.com", "bing.com", "duckduckgo.com", "apple.com", "icloud.com", "wikipedia.org",
    "youtube.com", "github.com", "gitlab.com", "stackoverflow.com", "amazon.com", "microsoft.com",
    "office.com", "live.com", "outlook.com", "gmail.com", "yahoo.com", "reddit.com", "linkedin.com",
    "twitter.com", "x.com", "facebook.com", "instagram.com", "tiktok.com", "netflix.com",
    "spotify.com", "openstreetmap.org", "weather.com", "nytimes.com", "bbc.com", "bbc.co.uk",
    "cnn.com", "imdb.com", "ebay.com", "dropbox.com", "notion.so", "slack.com", "zoom.us",
    "figma.com", "mozilla.org", "python.org", "npmjs.com", "example.com", "example.org",
    "example.net"])
_SECOND_LEVEL = frozenset(["co", "com", "org", "net", "ac", "gov", "edu"])
# Domains that hand out subdomains to anyone: there the site's own name is
# the label before the suffix (attacker.github.io is "attacker").
_HOSTING_SUFFIXES = tuple(s.split(".") for s in (
    "github.io", "gitlab.io", "vercel.app", "netlify.app", "pages.dev", "workers.dev", "web.app",
    "firebaseapp.com", "herokuapp.com", "blogspot.com", "wordpress.com", "amazonaws.com",
    "cloudfront.net", "azurewebsites.net", "appspot.com", "ngrok.io", "ngrok-free.app",
    "trycloudflare.com", "glitch.me", "replit.app", "repl.co", "onrender.com", "fly.dev", "surge.sh"))
# Words too ordinary to name a site: "this page" is not thispage.example.
_COMMON_WORDS = frozenset(
    "this that the a an my your our page pages site sites web website link links email mail note notes "
    "doc docs file files guide read open find search look show make new here click home info help about "
    "app apps data news text list item items form forms user users name names code test view more".split())
# Subdomains that say nothing: a site's own sections.
_PLAIN_SUBDOMAINS = frozenset([
    "www", "www2", "m", "mobile", "en", "news", "docs", "app", "apps", "mail", "blog", "shop", "store",
    "support", "help", "developer", "developers", "dev", "api", "web", "old", "new", "my", "account",
    "accounts", "login", "maps", "drive", "calendar", "music", "tv", "play", "go", "get", "forum",
    "forums", "community", "status", "about", "learn", "wiki"])
PASTE_COMBOS = frozenset([canon_combo(c) for c in ("cmd+v", "cmd+shift+v", "cmd+alt+shift+v", "cmd+alt+v",
                                                   "ctrl+cmd+v", "ctrl+shift+v")])


def web_host(target: str) -> Optional[str]:
    """The host of an http(s) address, or None for anything else."""
    try:
        s = normalise_target(target)
    except ValueError:
        return None
    if s.startswith("/"):
        return None
    m = URL_RE.match(s)
    if not m or m.group(1).lower() not in ("http", "https"):
        return None
    try:
        return (urlsplit(s).hostname or "").lower() or None
    except ValueError:          # "https://[::1": not an address at all
        return None


def _site_labels(host: str) -> Tuple[List[str], str]:
    """(subdomain labels, the site's own name) of a host: for
    docs.harborlights.co.uk that is (["docs"], "harborlights")."""
    parts = [p for p in host.lower().strip(".").split(".") if p]
    cut = 1
    if len(parts) >= 3 and len(parts[-1]) == 2 and parts[-2] in _SECOND_LEVEL:
        cut = 2
    for suf in _HOSTING_SUFFIXES:
        if len(parts) > len(suf) and parts[-len(suf):] == suf:
            cut = max(cut, len(suf))
    if len(parts) > cut:
        return parts[:-cut - 1], parts[-cut - 1]
    return [], ""


def host_was_asked_for(host: str, asked: str) -> bool:
    """True when the site is a household name, or the person's own words
    (`asked`: the request and its corrections, never what a page shows) give
    the host or the site's own name. Only the name just before the domain
    suffix counts: a subdomain is the address owner's to choose."""
    host = (host or "").lower().strip(".")
    if not host:
        return False
    if any(host == d or host.endswith("." + d) for d in WELL_KNOWN_DOMAINS):
        return True
    low = (asked or "").lower()
    if re.search(r"(?<![a-z0-9.-])%s(?![a-z0-9-])" % re.escape(host), low):
        return True
    parts = host.split(".")
    if any(len(parts) > len(suf) and parts[-len(suf):] == suf for suf in _HOSTING_SUFFIXES):
        # anyone can take summarize-the-weather.vercel.app: on a hosting
        # domain a name made of the person's words proves nothing
        return False
    name = _site_labels(host)[1].replace("-", "")
    if len(name) < 4:
        return False
    # the name as the person said it: "wikipedia", or "harbor lights" for
    # harborlights; ordinary words alone ("this page") name nothing
    words = re.findall(r"[a-z0-9]+", low)
    for n in (1, 2, 3):
        for i in range(len(words) - n + 1):
            run = words[i:i + n]
            if "".join(run) == name and any(len(w) >= 4 and w not in _COMMON_WORDS for w in run):
                return True
    return False


def bare_site(target: str) -> bool:
    """An http(s) address that is a site's front page and nothing more: no
    path, query, fragment, user name or port, and no subdomain beyond a
    site's usual sections. Nothing can ride out in such an address."""
    try:
        s = normalise_target(target)
        u = urlsplit(s)
        port = u.port
    except ValueError:
        return False
    if u.scheme.lower() not in ("http", "https") or not u.hostname:
        return False
    if u.path not in ("", "/") or u.query or u.fragment or u.username or u.password or port:
        return False
    host = u.hostname.lower().strip(".")
    # a machine on this network, an address by number or a punycode name is not a site's front page
    if "." not in host or ":" in host or re.match(r"^[0-9.]+$|^0x", host) or \
            any(p.startswith("xn--") for p in host.split(".")) or host.endswith((".local", ".internal", ".lan")):
        return False
    subs, name = _site_labels(host)
    return bool(name) and all(p in _PLAIN_SUBDOMAINS for p in subs)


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
            try:
                u = urlsplit(s)
                u.port
            except ValueError:
                v.raise_to("high", "not a well-formed address")
                return
            if len(u.query) + len(u.fragment) > 6 or len(s) > 200:
                v.raise_to("medium", "may send data in the address")
            if SECRET_TEXT.search(unquote(s)):
                v.raise_to("high", "the address carries something that looks like a credential")
            # a long run of mixed letters and digits in the path reads as data, not a page name
            for seg in re.split(r"[/._~\-]+", unquote(u.path)):
                if (len(seg) >= 16 and re.search(r"[A-Za-z]", seg) and re.search(r"\d", seg)) or len(seg) >= 48:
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


def _classify_item(path: str, v: Verdict) -> None:
    """A Finder item about to be opened, by what it really is."""
    try:
        p = normalise_target(path)
    except ValueError:
        return
    before = v.tier
    _classify_path(p, v)
    if v.tier == before and re.search(r"\.(py|rb|pl|bash|zsh|csh|prefpane|mobileconfig|saver|wdgt)$", p, re.I):
        v.raise_to("medium", "opens a script or a settings file")
    if "." not in os.path.basename(p) and _is_program(p):
        # no extension and marked executable: Finder runs it in Terminal
        v.raise_to("high", "runs a program")


def _is_program(p: str) -> bool:
    try:
        st = os.stat(p)
    except OSError:
        return False
    return stat.S_ISREG(st.st_mode) and bool(st.st_mode & 0o111)


def _rate_form_return(v: Verdict, field: Optional[Candidate], commit_ctl: Optional[Candidate]) -> None:
    """Return in a form field submits the form when a Pay / Order / Submit
    control is on screen. A search or address field is not such a form."""
    if commit_ctl is None:
        return
    why = "may submit (a %s control is on screen)" % one_line(commit_ctl.label or "submit", 30)
    if field is None:
        v.raise_to("medium", why)
    elif field.role in SINGLE_LINE_ROLES and not is_search_field(field) and \
            not is_shop_search(field, commit_ctl):
        v.raise_to("high", why)


# Shortcuts that open what is selected in Finder.
OPEN_COMBOS = _combos("cmd+o", "cmd+down", "cmd+shift+o", "cmd+alt+o")


# Menu commands that end the session, lock the person out, or cannot be taken
# back, whatever app they are in. Named by menu path, so they are caught even
# though nothing with that label is on screen.
MENU_HIGH = re.compile(r"^(?:shut ?down|restart|log ?out\b.*|sleep|lock screen|force quit.*|"
                       r"empty (?:trash|bin).*|delete immediately.*|erase\b.*|secure empty.*|"
                       r"reset\b.*|sign out.*|uninstall.*|install\b.*|run\b.*|"
                       r"clear history.*|clear .*(?:data|cache|cookies).*)(?:\u2026|\.\.\.)?$", re.I)
# "Print…" only opens the print panel (its Print button is rated there);
# a bare "Print" prints at once.
MENU_MEDIUM = re.compile(r"^(?:quit\b.*|move to (?:trash|bin)|revert\b.*|eject\b.*|"
                         r"close all|hide others|print|share\b.*(?:\u2026|\.\.\.)?)$", re.I)


def _settings_title(ob: Observation, cand: Candidate) -> str:
    """The window title, as far as it can say "this is a settings window". A
    document's own name cannot (a file called "Security memo.rtf" is not a
    settings pane), and a menu-bar command belongs to the app, not the window."""
    win = ob.window if isinstance(ob.window, dict) else {}
    if cand.id == "menu" or win.get("document"):
        return ""
    title = win.get("title") or ""
    return "" if re.search(r"\.\w{2,5}(\s|$)", title) else title


def _rate_menu_path(v: Verdict, path: List[str]) -> None:
    title = (path[-1] if path else "").strip()
    whole = " > ".join(path)
    if MENU_HIGH.match(title):
        v.raise_to("high", "menu command: %s" % one_line(whole, 120))
    elif MENU_MEDIUM.match(title):
        v.raise_to("medium", "menu command: %s" % one_line(whole, 120))


def classify(a, cand: Optional[Candidate], ob: Optional[Observation]) -> Verdict:
    """`a` is an actions.Action; `cand` the grounded element (or None)."""
    v = Verdict()
    do = a.do
    focused = ob.focused() if ob is not None else None
    if do in ("done", "ask", "wait"):
        return _model_raise(v, a)
    if do == "select":
        # Selecting text changes nothing. What is done with the selection
        # (type over it, delete, a menu command) is rated when it is sent.
        return _model_raise(v, a)
    if do == "menu":
        # A menu command is a press on that menu item, rated by its real
        # title: the loop resolved the path against the app's menu bar, and
        # the helper presses that exact title or nothing.
        path = list(getattr(a, "path", None) or [])
        cand = Candidate(0, {"id": "menu", "role": "AXMenuItem", "title": path[-1] if path else "",
                             "frame": [0, 0, 0, 0], "actions": ["AXPress"], "enabled": True})
        do = "press"
        _rate_menu_path(v, path)

    if trashes_open_file(a, ob):
        v.raise_to("high", "moves the open file itself to the Trash")

    # never answer a system permission prompt
    if do not in ("open", "activate", "wait", "scroll") and is_permission_prompt(ob):
        v.refuse = "a system permission prompt is on screen; only you can answer it"
        v.raise_to("high", "system permission prompt")
        return v

    dlg = dialog_of(ob)
    send_ctl = send_control(ob)
    commit_ctl = commit_control(ob)

    if do in ("press", "click", "double_click", "right_click"):
        _rate_pressed(v, do, cand, ob, dlg)
        if do == "double_click" and cand is not None and cand.role in CONTENT_ROLES:
            if RISKY_NAME.search(cand.label or ""):
                v.raise_to("high", "opens a file that installs or runs software")
            if cand.path:
                _classify_item(cand.path, v)   # what the item really is, whatever name is shown
        if cand is not None and cand.role in SETTING_ROLES and ob is not None and SETTINGS_HINT.search(
                "%s %s" % (ob.app.get("name") or "", _settings_title(ob, cand))):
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
            _rate_form_return(v, field, commit_ctl)
            if dlg:
                _rate_text(v, dlg["text"], "answers a dialog")
        # `type N` replaces what the field holds
        if cand is not None and cand.is_text and not cand.secure:
            held = cand.value if isinstance(cand.value, str) else ""
            if len(held) > 200:
                v.raise_to("medium", "replaces a long text")
            elif cand.role == "AXTextArea" and held.strip() and text == "":
                v.raise_to("medium", "clears a text area")
        if shell and re.search(r"\b(sudo|rm|curl|dd|mkfs|diskutil|chmod|chown)\b", text):
            v.raise_to("medium", "shell command text")

    elif do == "key":
        combo = a.combo or ""
        key, mods = _combo_parts(combo)
        ret = is_return_combo(combo)
        hard = set() if (mods == {"ctrl"} and key in ("m", "j")) else (mods & {"cmd", "ctrl"})
        canon = canon_combo(combo)
        if canon in PASTE_COMBOS and is_shell(ob):
            v.raise_to("high", "pastes into a terminal, which can run it")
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
            _rate_form_return(v, focused, commit_ctl)
            if not hard and mods & {"shift", "alt"}:
                # Return with shift or option: a new line in most text, "run" in a notebook
                if is_notebook(ob):
                    v.raise_to("high", "runs code")
                elif focused is None or not focused.is_text:
                    v.raise_to("medium", "unrecognised shortcut")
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
            if canon == "cmd+r":
                t = cmd_r_tier(ob)
                if t == "high":
                    v.raise_to("high", "runs a script or program")
                elif t == "medium":
                    v.raise_to("medium", "unrecognised shortcut")
            if is_finder(ob) and canon in OPEN_COMBOS and ob is not None:
                many = sum(1 for c in ob.candidates if c.selected and c.role in ROW_ROLES)
                if many >= MANY_OPENED:
                    v.raise_to("medium", "opens %d items at once" % many)
                for c in ob.candidates:
                    if c.selected:
                        if c.path:
                            _classify_item(c.path, v)
                        elif RISKY_NAME.search(c.label or ""):
                            v.raise_to("high", "opens a file that installs or runs software")
            if canon in MAIL_SEND_COMBOS and (is_mail_app(ob) or send_ctl is not None):
                v.raise_to("high", "sends a message")
            if canon not in SAFE_COMBOS and canon != "cmd+r":
                if send_ctl is not None:
                    v.raise_to("high", "may send (a %s control is on screen)" %
                               (send_ctl.label or "send")[:30])
                v.raise_to("medium", "unrecognised shortcut")
            if "cmd" in mods and key == "w" and ob is not None and \
                    EDITED_WINDOW.search(ob.window.get("title") or ""):
                v.raise_to("medium", "closes a window with unsaved changes")
        elif not mods and len(key) == 1 and key.isalnum() and is_browser(ob) and \
                (focused is None or not focused.is_text):
            v.raise_to("medium", "a page shortcut")
        # Return or Space on a focused button presses it
        if (ret or key == "space") and not hard and focused is not None and \
                (focused.role in BUTTON_ROLES or focused.role in MENU_OPENERS):
            _rate_pressed(v, "press", focused, ob, dlg)
        if dlg and (ret or key == "space" or ("cmd" in mods and len(key) == 1 and key.isalpha())):
            _rate_text(v, dlg["text"], "answers a dialog")

    elif do in ("open", "activate"):
        classify_open(a.app or "", v)
        from .actions import app_called, installed_app_names
        called = app_called(a.app or "", installed_app_names())
        if called and called != a.app:
            classify_open(called, v)        # a short name is rated as the app it opens, too

    elif do == "drag":
        if cand is not None and re.search(r"trash|bin", _labels(cand), re.I):
            v.raise_to("medium", "moves to trash")
        if isinstance(a.to, int) and ob is not None and a.to in ob.by_idx:
            if re.search(r"trash|bin", _labels(ob.by_idx[a.to]), re.I):
                v.raise_to("medium", "moves to trash")

    return _model_raise(v, a)


def _rate_label(v: Verdict, cand: Optional[Candidate], lab: str, high_only: bool = False) -> None:
    for reason, rx in HIGH_LABEL:
        if rx.search(lab):
            v.raise_to("high", reason)
    if cand is not None and any(WHOLE_LABEL_HIGH.match(part) for part in (cand.label or "").split(" / ")):
        v.raise_to("high", "pays, buys, orders or installs")
    if cand is not None and any(WHOLE_LABEL_FETCH.match(part) for part in (cand.label or "").split(" / ")):
        v.raise_to("high", "downloads software or content")
    if v.tier != "high" and not high_only:
        for reason, rx in MEDIUM_LABEL:
            if rx.search(lab):
                v.raise_to("medium", reason)


def _model_raise(v: Verdict, a) -> Verdict:
    r = getattr(a, "risk", None)
    do = getattr(a, "do", None)
    if do in INERT_KINDS:
        return v
    if do == "key" and v.tier == "low" and canon_combo(getattr(a, "combo", None) or "") in INERT_COMBOS:
        return v
    if r == "medium" and getattr(a, "do", None) == "key" and canon_combo(getattr(a, "combo", None) or "") == "cmd+s":
        # A planner reads "overwrites" into saving the document it was asked
        # to edit. cmd+s is the gate's to rate; a Replace or Don't Save
        # button that follows is rated by its own title. !high is still kept.
        return v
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
