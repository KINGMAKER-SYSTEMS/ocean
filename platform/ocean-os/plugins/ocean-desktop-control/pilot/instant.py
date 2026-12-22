"""Commands that need no model.

A request that is, in whole, one plain command is turned straight into the
command line the planner would have written for it: open or switch to an app
by name, scroll, press a key, a standard edit command, or click the one
control on screen that has exactly that name. Nothing is asked of a model,
so the first action follows the look at the screen by a few milliseconds.

This is a shortcut past planning only. The line it returns is parsed,
validated, rated by the risk gate and run by the same code as a planner
reply, so "click Send" still stops at a review card. Anything that is not
unmistakably one of these commands returns None and the planner is asked.
"""

import os
import re
import time
from typing import List, Optional, Sequence, Tuple

from .actions import APP_DIRS, COMBO_RE, normalise_combo
from .observe import Observation
from .risk import is_browser, is_finder

MAX_CHARS = 80

_LEAD = re.compile(r"^(?:(?:hey|ok|okay|alright|all right|so|um|uh|now|please|just|can you|could you|would you|will you|"
                   r"go ahead and|i need you to|i want you to)[\s,]+)+", re.I)     # speech brings its fillers with it
_TAIL = re.compile(r"(?:[\s,]+(?:please|for me|now|thanks|thank you|real quick|quickly|for a sec|for a second))+$", re.I)

# Mean the same thing in every Mac app.
EDIT = {
    "undo": ("cmd+z", "Undone."), "undo that": ("cmd+z", "Undone."),
    "redo": ("cmd+shift+z", "Redone."), "redo that": ("cmd+shift+z", "Redone."),
    "copy": ("cmd+c", "Copied."), "copy that": ("cmd+c", "Copied."),
    "copy this": ("cmd+c", "Copied."), "copy it": ("cmd+c", "Copied."),
    "paste": ("cmd+v", "Pasted."), "paste it": ("cmd+v", "Pasted."),
    "paste that": ("cmd+v", "Pasted."),
    "cut": ("cmd+x", "Cut."), "cut that": ("cmd+x", "Cut."), "cut it": ("cmd+x", "Cut."),
    "select all": ("cmd+a", "Selected everything."),
    "select everything": ("cmd+a", "Selected everything."),
    "minimize": ("cmd+m", "Minimized."), "minimize this": ("cmd+m", "Minimized."),
    "minimize the window": ("cmd+m", "Minimized."), "minimize this window": ("cmd+m", "Minimized."),
    "full screen": ("ctrl+cmd+f", "Full screen."), "make it full screen": ("ctrl+cmd+f", "Full screen."),
}
# Only where the shortcut means this: in TextEdit, cmd+t is the Fonts panel
# and cmd+[ changes the text.
NAV = {
    "go back": ("cmd+[", "Went back."), "back": ("cmd+[", "Went back."),
    "go forward": ("cmd+]", "Went forward."), "forward": ("cmd+]", "Went forward."),
    "new tab": ("cmd+t", "Opened a new tab."), "open a new tab": ("cmd+t", "Opened a new tab."),
    "close tab": ("cmd+w", "Closed the tab."), "close this tab": ("cmd+w", "Closed the tab."),
    "close the tab": ("cmd+w", "Closed the tab."),
    "new window": ("cmd+n", "Opened a new window."),
    "open a new window": ("cmd+n", "Opened a new window."),
}
BROWSER_ONLY = {
    "reload": ("cmd+r", "Reloaded."), "refresh": ("cmd+r", "Reloaded."),
    "reload the page": ("cmd+r", "Reloaded."), "refresh the page": ("cmd+r", "Reloaded."),
    "reload this page": ("cmd+r", "Reloaded."), "refresh this page": ("cmd+r", "Reloaded."),
}

_SCROLL = re.compile(r"^scroll (up|down|left|right)(?: (a bit|a little|a lot|more|\d{1,2}))?$")
_AMOUNT = {None: 5, "more": 5, "a bit": 2, "a little": 2, "a lot": 15}

_OPEN = re.compile(r"^(?:open up|open|launch|start|run|switch to|switch over to|go to|bring up|"
                   r"pull up|show me|show)\s+(?:the\s+)?(.+?)(?:\s+app(?:lication)?)?$")
_PRESS = re.compile(r"^(press|hit)\s+(?:the\s+)?(.+)$")
_CLICK = re.compile(r"^(?:click on|click|tap on|tap|press|hit|push|choose|select|pick)\s+(?:the\s+)?(.+?)"
                    r"(?:\s+(?:button|tab|link|menu item|menu|item|checkbox|check box|option|icon))?$")

# Spoken names for keys, on top of what normalise_combo knows.
_KEY_WORDS = (("space bar", "space"), ("spacebar", "space"), ("page down", "pagedown"),
              ("page up", "pageup"), ("up arrow", "up"), ("down arrow", "down"),
              ("left arrow", "left"), ("right arrow", "right"), ("arrow up", "up"),
              ("arrow down", "down"), ("arrow left", "left"), ("arrow right", "right"),
              ("forward delete", "forward_delete"))
_NAMED_KEY = re.compile(r"^(?:f[0-9]{1,2}|return|escape|tab|space|delete|forward_delete|up|down|left|"
                        r"right|home|end|pageup|pagedown)$")
_KEY_SAY = {"return": "Return", "escape": "Escape", "tab": "Tab", "space": "Space", "delete": "Delete",
            "forward_delete": "Forward Delete", "up": "Up", "down": "Down", "left": "Left",
            "right": "Right", "home": "Home", "end": "End", "pageup": "Page Up", "pagedown": "Page Down"}

_apps_cache = [0.0, []]  # type: List


def installed_apps(max_age_s: float = 60.0) -> List[str]:
    """Names of the apps in the standard application folders, the only places
    `open` looks for an app by name. Read again at most once a minute."""
    now = time.monotonic()
    if _apps_cache[1] and now - _apps_cache[0] < max_age_s:
        return list(_apps_cache[1])
    names = []  # type: List[str]
    for d in APP_DIRS:
        try:
            for f in os.listdir(os.path.expanduser(d)):
                if f.endswith(".app") and not f.startswith("."):
                    names.append(f[:-4])
        except OSError:
            continue
    _apps_cache[0], _apps_cache[1] = now, names
    return list(names)


def clean(text: str) -> str:
    """The request without greetings and politeness, lower-cased."""
    t = " ".join((text or "").split()).strip(" .!?,")
    prev = None
    while prev != t:
        prev = t
        t = _LEAD.sub("", t)
        t = _TAIL.sub("", t).strip(" .!?,")
    return t.lower()


def _quotable(s: str) -> bool:
    return bool(s) and not re.search(r'["\\\r\n]', s)


def _label(s: Optional[str]) -> str:
    s = " ".join((s or "").lower().split())
    return re.sub(r"(?:\u2026|\.\.\.|:)+$", "", s).strip()


def _line(command: str, summary: str) -> str:
    return '%s ; done "%s"' % (command, summary)


def _key(rest: str) -> Optional[str]:
    """`rest` as a key combo the loop accepts ("command s" -> "cmd+s"), or None."""
    k = re.sub(r"\s+keys?$", "", rest.strip())
    for spoken, name in _KEY_WORDS:
        k = k.replace(spoken, name)
    if not k or len(k) > 30:
        return None
    combo = normalise_combo(k)
    if not COMBO_RE.match(combo):
        return None
    parts = combo.split("+")
    # a bare word is a key only when it is a named key or one character
    if len(parts) == 1 and not (_NAMED_KEY.match(parts[0]) or len(parts[0]) == 1):
        return None
    return combo


def _say_key(combo: str) -> str:
    parts = combo.split("+")
    return "+".join(parts[:-1] + [_KEY_SAY.get(parts[-1], parts[-1])])


def _one_named(ob: Observation, name: str) -> Optional[Tuple[int, str]]:
    """The one enabled element on screen whose name is exactly `name`."""
    want = _label(name)
    if not want:
        return None
    hits = [c for c in ob.candidates if c.enabled and c.label and _label(c.label) == want]
    if len(hits) != 1:
        return None
    return hits[0].idx, hits[0].label


def instant_command(text: str, ob: Observation, app_names: Sequence[str]) -> Optional[Tuple[str, str]]:
    """(rule, reply line) when `text` is, in whole, one plain command; else None.

    `app_names` are the apps `open` could find by name (installed and running).
    The reply line is in the planner's own format and ends with `done`."""
    if not text or len(text) > MAX_CHARS * 2 or "\n" in text.strip():
        return None
    t = clean(text)
    if not t or len(t) > MAX_CHARS:
        return None

    if t in EDIT:
        combo, said = EDIT[t]
        return "edit", _line("key " + combo, said)
    if t in NAV and (is_browser(ob) or is_finder(ob)):
        combo, said = NAV[t]
        return "navigate", _line("key " + combo, said)
    if t in BROWSER_ONLY and is_browser(ob):
        combo, said = BROWSER_ONLY[t]
        return "navigate", _line("key " + combo, said)

    m = _SCROLL.match(t)
    if m:
        how = m.group(2)
        amount = _AMOUNT[how] if how in _AMOUNT else max(1, min(50, int(how)))
        return "scroll", _line("scroll %s %d" % (m.group(1), amount), "Scrolled %s." % m.group(1))

    m = _OPEN.match(t)
    if m:
        want = m.group(1).strip()
        for name in app_names:
            if isinstance(name, str) and name.lower() == want and _quotable(name):
                return "open", _line('open "%s"' % name, "Opening %s." % name)
        # not an app by that name: a file, a folder, a site. The planner's job.
        return None

    named = None
    m = _CLICK.match(t)
    if m:
        named = _one_named(ob, m.group(1))
    key = None
    m = _PRESS.match(t)
    if m:
        key = _key(m.group(2))
    if key and named:
        return None     # "press delete" with a Delete button on screen: not ours to guess
    if key:
        return "key", _line("key " + key, "Pressed %s." % _say_key(key))
    if named and _quotable(named[1]):
        return "click", _line("click %d" % named[0], "Clicked %s." % named[1][:60])
    return None
