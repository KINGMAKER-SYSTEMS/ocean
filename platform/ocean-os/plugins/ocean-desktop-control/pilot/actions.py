"""Action schema: tolerant parsing, strict validation, execution through deskd.

The vocabulary is a set of general primitives. Nothing here knows about any
particular app."""

import json
import os
import re
import time
from typing import Any, Dict, List, Optional, Tuple

from .deskd_client import NotFound, BadRequest, NotPermitted, DeskdTimeout
from .observe import Candidate, Observation, ROW_ROLES, one_line

KINDS = ("press", "click", "double_click", "right_click", "type", "select", "key", "scroll", "drag",
         "open", "activate", "menu", "wait", "done", "ask")
INPUT_KINDS = frozenset(["press", "click", "double_click", "right_click", "type", "select", "key",
                         "scroll", "drag", "open", "activate", "menu"])
ALIASES = {"tap": "click", "left_click": "click", "doubleclick": "double_click",
           "double": "double_click", "rightclick": "right_click", "hotkey": "key",
           "keys": "key", "press_key": "key", "keypress": "key", "write": "type",
           "input": "type", "launch": "open", "open_app": "open", "switch": "activate",
           "focus_app": "activate", "finish": "done", "finished": "done", "stop": "done",
           "sleep": "wait", "question": "ask", "call_user": "ask", "select": "click"}
COMBO_RE = re.compile(r"^(?:(?:cmd|command|ctrl|control|alt|option|opt|shift|fn)\+)*"
                      r"(?:[a-z0-9]|f[0-9]{1,2}|return|enter|escape|esc|tab|space|delete|backspace|"
                      r"forward_delete|forwarddelete|up|down|left|right|home|end|pageup|pagedown|"
                      r"page_up|page_down|[`\-=\[\];',./\\])$")
# The only folders `open` looks in for an app given by name.
APP_DIRS = ("/Applications", "/System/Applications", "/System/Applications/Utilities",
            "/Applications/Utilities", "~/Applications")
SUMMARY_MAX = 6000      # a done can carry an answer: a synopsis of 30 emails was cut off at 300
MOD_NAMES = {"command": "cmd", "control": "ctrl", "option": "alt", "opt": "alt", "esc": "escape",
             "enter": "return", "backspace": "delete", "pgup": "pageup", "pgdn": "pagedown"}


class InvalidAction(Exception):
    pass


class Refused(Exception):
    """The pilot will not perform this action at all (secure field, system
    permission prompt)."""


class Action(object):
    __slots__ = ("do", "target", "point", "text", "combo", "dx", "dy", "app", "ms", "summary",
                 "question", "risk", "to", "raw", "mods", "path", "occurrence")

    def __init__(self, do):
        self.do = do
        self.target = None    # type: Optional[int]
        self.point = None     # type: Optional[Tuple[float, float]]  normalised 0..1000
        self.text = None
        self.combo = None
        self.dx = 0
        self.dy = 0
        self.app = None
        self.ms = None
        self.summary = None
        self.question = None
        self.risk = None
        self.to = None        # drag destination: int index or (x, y)
        self.raw = None
        self.mods = ()        # modifier keys held for a click: ("cmd",), ("shift",) ...
        self.path = None      # a menu command: ["File", "Compress"]
        self.occurrence = None  # select: which one, when the text is there more than once (1 is the first)

    def describe(self, ob: Optional[Observation] = None) -> str:
        """One line for the action history, notes, captions and the journal.
        Screen-derived names in it are single-line (observe.one_line)."""
        return one_line(self._describe(ob), 400)

    def copy(self) -> "Action":
        b = Action(self.do)
        for k in self.__slots__:
            setattr(b, k, getattr(self, k))
        return b

    def _describe(self, ob: Optional[Observation] = None) -> str:
        t = ""
        if self.target is not None:
            c = ob.by_idx.get(self.target) if ob else None
            t = " [%d]%s" % (self.target, (' "%s"' % c.label[:40]) if c and c.label else "")
        elif self.point is not None:
            t = " @%d,%d" % (self.point[0], self.point[1])
        if self.do == "type":
            return "type%s %s" % (t, json.dumps(redact_text(self.text or "", 40)))
        if self.do == "select":
            return "select%s %s%s" % (t, json.dumps(redact_text(self.text or "", 40)),
                                      " %d" % self.occurrence if self.occurrence else "")
        if self.do == "drag" and isinstance(self.to, int):
            d = ob.by_idx.get(self.to) if ob else None
            return "drag%s to [%d]%s" % (t, self.to, (' "%s"' % d.label[:40]) if d and d.label else "")
        if self.do == "key":
            return "key %s" % self.combo
        if self.do in ("open", "activate"):
            return "%s %s" % (self.do, self.app)
        if self.do == "menu":
            return "menu %s" % " > ".join(self.path or [])
        if self.do == "scroll":
            return "scroll%s dx=%s dy=%s" % (t, self.dx, self.dy)
        if self.do == "wait":
            return "wait %sms" % self.ms
        if self.do == "done":
            return "done: %s" % (self.summary or "")
        if self.do == "ask":
            return "ask: %s" % (self.question or "")
        return "%s%s%s" % (self.do, t, (" +" + "+".join(self.mods)) if self.mods else "")

    def key(self) -> str:
        # everything that makes two commands different commands: opening one
        # file and then another is not the same thing tried twice
        what = "|".join(str(getattr(self, k, None)) for k in ("app", "place", "to", "dx", "dy", "query")
                        if getattr(self, k, None) not in (None, 0, ""))
        return "%s|%s|%s|%s|%s%s%s" % (self.do, self.target, self.point, self.combo,
                                      (self.text or "")[:80], ("|" + what[:300]) if what else "",
                                      ("|" + "+".join(self.mods)) if self.mods else
                                      ("|" + ">".join(self.path)) if self.path else
                                      ("|#%d" % self.occurrence) if self.occurrence else "")

    def public(self, ob: Optional[Observation] = None, secure: bool = False) -> Dict[str, Any]:
        d = {"do": self.do}  # type: Dict[str, Any]
        if self.target is not None:
            d["target"] = self.target
        if self.point is not None:
            d["point"] = [self.point[0], self.point[1]]
        if self.text is not None:
            d["text"] = "[secure]" if secure else redact_text(self.text, 200)
        for k in ("combo", "app", "ms", "summary", "question", "risk"):
            v = getattr(self, k)
            if v is not None:
                d[k] = v
        if self.do in ("scroll", "drag") and (self.dx or self.dy):
            d["dx"], d["dy"] = self.dx, self.dy
        if self.mods:
            d["modifiers"] = list(self.mods)
        if self.path:
            d["path"] = list(self.path)
        return d


def redact_text(s: str, n: int = 200) -> str:
    return s if len(s) <= n else s[:n] + "\u2026"


# ---------------------------------------------------------------------------
# tolerant parsing
# ---------------------------------------------------------------------------

_FENCE = re.compile(r"```(?:json|JSON)?\s*(.*?)```", re.S)
_UITARS = re.compile(r"\b(click|left_single|left_double|right_single|double_click|right_click|"
                     r"type|hotkey|press|scroll|drag|finished|wait|call_user|open_app)\s*\((.*?)\)\s*$",
                     re.M | re.S)
_BOX = re.compile(r"\(?\s*(-?\d+(?:\.\d+)?)\s*,\s*(-?\d+(?:\.\d+)?)\s*\)?")
_KW = re.compile(r"(\w+)\s*=\s*(['\"])(.*?)\2", re.S)


def parse_uitars(text: str) -> List[Dict[str, Any]]:
    out = []
    for m in _UITARS.finditer(text):
        name, args = m.group(1), m.group(2)
        kw = {k: v for k, _, v in _KW.findall(args)}
        a = {}  # type: Dict[str, Any]
        box = kw.get("start_box") or kw.get("point")
        if box:
            bm = _BOX.search(box)
            if bm:
                a["target"] = {"x": float(bm.group(1)), "y": float(bm.group(2))}
        if name in ("click", "left_single"):
            a["do"] = "click"
        elif name in ("left_double", "double_click"):
            a["do"] = "double_click"
        elif name in ("right_single", "right_click"):
            a["do"] = "right_click"
        elif name == "type":
            a["do"], a["text"] = "type", kw.get("content", "").replace("\\n", "\n")
        elif name in ("hotkey", "press"):
            a["do"], a["combo"] = "key", "+".join(kw.get("key", "").split())
        elif name == "scroll":
            d = kw.get("direction", "down")
            a["do"] = "scroll"
            a["dy"] = {"down": 5, "up": -5}.get(d, 0)
            a["dx"] = {"right": 5, "left": -5}.get(d, 0)
        elif name == "drag":
            a["do"] = "drag"
            eb = kw.get("end_box")
            if eb:
                bm = _BOX.search(eb)
                if bm:
                    a["to"] = {"x": float(bm.group(1)), "y": float(bm.group(2))}
        elif name == "finished":
            a["do"], a["summary"] = "done", kw.get("content", "")
        elif name == "wait":
            a["do"], a["ms"] = "wait", 1000
        elif name == "call_user":
            a["do"], a["question"] = "ask", kw.get("content", "I need your help.")
        elif name == "open_app":
            a["do"], a["app"] = "open", kw.get("app_name", "")
        out.append(a)
    return out


# ---------------------------------------------------------------------------
# command lines: the short reply format
#
# A reply costs about 25 ms per generated token on the local planner, so the
# default format is one line of plain commands ("press 14", "key cmd+s",
# 'type 3 "hello" ; key return') instead of a JSON object. Each command maps
# onto the same raw action dict the JSON format carries, so validation, the
# risk gate and execution do not know which format the model used.
# ---------------------------------------------------------------------------

_CMD_WORDS = {"press": "press", "click": "click", "dclick": "double_click",
              "double_click": "double_click", "doubleclick": "double_click",
              "rclick": "right_click", "right_click": "right_click", "rightclick": "right_click",
              "type": "type", "key": "key", "scroll": "scroll", "drag": "drag", "open": "open",
              "activate": "activate", "wait": "wait", "done": "done", "ask": "ask",
              # a menu-bar command by name; the loop finds the real item first
              "menu": "menu",
              # text in a field by naming it; the helper finds it and selects it
              "select": "select", "select_text": "select", "highlight": "select",
              # expanded by the loop into the go-to-folder keys before anything runs
              "goto": "goto", "go_to": "goto",
              # answered by the loop from the app's own menus; touches nothing
              "find": "find", "commands": "find",
              # answered by the loop from the disk (file names and the text of plain documents); touches nothing
              "search": "search", "files": "search", "locate": "search", "grep": "search",
              # answered by the loop from this Mac's own help books; touches nothing
              "help": "help", "howto": "help", "manual": "help",
              # answered by the loop from a look at the screen by the local screen model; touches nothing
              "look": "look", "see": "look",
              # written or drawn on the person's screen by the loop; touches nothing
              "show": "show", "note": "show", "point": "point"}
_RISK_MARK = {"!high": "high", "!medium": "medium", "!low": "low"}
_CLICK_KINDS = ("click", "double_click", "right_click")
_MOD_WORDS = {"cmd": "cmd", "command": "cmd", "shift": "shift", "alt": "alt", "option": "alt",
              "opt": "alt", "ctrl": "ctrl", "control": "ctrl"}


def _mods_of(tok: str) -> Optional[List[str]]:
    """["cmd", "shift"] for "cmd+shift"; None when any part is not a modifier."""
    out = []  # type: List[str]
    for p in [x for x in tok.lower().strip("+").split("+") if x]:
        m = _MOD_WORDS.get(p)
        if m is None:
            return None
        if m not in out:
            out.append(m)
    return out or None


def _cmd_text(toks: List[Tuple[str, Any]]) -> str:
    return " ".join(json.dumps(v) if k == "s" else str(v) for k, v in toks)
_INT_RE = re.compile(r"^[\[#(]?(-?\d+)[\])]?[,.]?$")
_DURATION = re.compile(r"^(\d+(?:\.\d+)?)(ms|s|sec|secs|seconds?)$", re.I)
_POINT_TOK = re.compile(r"^[\[(]?(-?\d+),(-?\d+)[\])]?[,.]?$")
# The prompt tells the model to join at most this many commands in one reply.
MAX_COMMANDS_PER_REPLY = 12
_FENCE_LINE = re.compile(r"^`{3,}\w*$")


def _cmd_tokens(line: str) -> List[List[Tuple[str, Any]]]:
    """Split a line into commands (at ';') of tokens: ("w", word) or ("s", text).
    A double-quoted token uses JSON string escapes. Raises InvalidAction on an
    unterminated string."""
    cmds = [[]]  # type: List[List[Tuple[str, Any]]]
    i, n = 0, len(line)
    while i < n:
        c = line[i]
        if c.isspace():
            i += 1
        elif c == ";":
            cmds.append([])
            i += 1
        elif c == '"':
            j = i + 1
            while j < n:
                if line[j] == "\\":
                    j += 2
                    continue
                if line[j] == '"' and (j + 1 >= n or line[j + 1].isspace() or line[j + 1] == ";"):
                    break
                if line[j] == '"' and '"' not in line[j + 1:]:
                    break   # the last quote on the line closes it whatever follows
                # any other quote is part of the name: press "Compress "Images""
                j += 1
            if j >= n:
                raise InvalidAction("unterminated string")
            frag = line[i:j + 1]
            try:
                val = json.loads(frag)
            except ValueError:
                # a raw control character or stray backslash: take it literally
                val = frag[1:-1].replace('\\"', '"').replace("\\n", "\n").replace("\\t", "\t")
            cmds[-1].append(("s", val))
            i = j + 1
        else:
            j = i
            while j < n and not line[j].isspace() and line[j] not in ';"':
                j += 1
            cmds[-1].append(("w", line[i:j]))
            i = j
    return [c for c in cmds if c]


def _int_tok(tok: Tuple[str, Any]) -> Optional[int]:
    if tok[0] != "w":
        return None
    m = _INT_RE.match(tok[1])
    return int(m.group(1)) if m else None


_ROLE_WORD = re.compile(r"^[A-Za-z]{2,20}$")


def _named_target(args: List[Tuple[str, Any]]) -> Optional[Tuple[Optional[str], str]]:
    """(role or None, name) for `"Save"`, `button "Save"`, `menu item "Copy"`:
    at most two plain words, then one quoted name."""
    if not args or args[-1][0] != "s" or len(args) > 3:
        return None
    name = str(args[-1][1]).strip()
    if not name or len(name) > 120 or any(ch in name for ch in "\n\r\t"):
        return None
    words = []
    for t in args[:-1]:
        if t[0] != "w" or not _ROLE_WORD.match(str(t[1])):
            return None
        words.append(str(t[1]).lower())
    return ("".join(words) or None), name


def _one_command(toks: List[Tuple[str, Any]]) -> Dict[str, Any]:
    if not toks or toks[0][0] != "w":
        raise InvalidAction("not a command")
    word = toks[0][1].lower().rstrip(":")
    mods = None  # type: Optional[List[str]]
    # A click with a key held, as planners write it: "cmd+click 30", or as a
    # key, "key cmd+click 30". Both are the click, with modifiers.
    if word in ("key", "press") and len(toks) >= 3 and toks[1][0] == "w" and "+" in toks[1][1]:
        head, _, tail = toks[1][1].lower().rpartition("+")
        if _CMD_WORDS.get(tail) in _CLICK_KINDS + ("press",) and _mods_of(head):
            mods, word, toks = _mods_of(head), tail, [toks[0]] + toks[2:]
    elif "+" in word:
        head, _, tail = word.rpartition("+")
        if _CMD_WORDS.get(tail) in _CLICK_KINDS + ("press",) and _mods_of(head):
            mods, word = _mods_of(head), tail
    do = _CMD_WORDS.get(word)
    if do is None:
        raise InvalidAction("not a command")
    args = []  # type: List[Tuple[str, Any]]
    if do == "wait" and len(toks) == 2 and toks[1][0] == "w":
        m = _DURATION.match(toks[1][1])         # "wait 400ms", "wait 2s"
        if m:
            toks = [toks[0], ("w", str(int(float(m.group(1)) * (1000 if m.group(2).lower().startswith("s") else 1))))]
    for t in toks[1:]:
        if t[0] == "w" and t[1][:1] == "@" and t[1][1:2].isdigit():
            t = (t[0], t[1][1:])                # "click @338,535": how its own steps are written back to it
        m = _POINT_TOK.match(t[1]) if t[0] == "w" else None
        if m:                       # "click 467,520": a point written with a comma
            args += [("w", m.group(1)), ("w", m.group(2))]
        else:
            args.append(t)
    num_hint = None  # type: Optional[int]
    if do in _CLICK_KINDS + ("press", "type") and args and args[0][0] == "w":
        # `press 64 "Bench"` and `press [13] "4"`: a number with the element's
        # name after it, the way the element list and the action history
        # print one. The name is the target (numbers move, names do not) and
        # the number says which one was meant if the name is not enough.
        # `press [13]` alone is press 13.
        br = _BRACKET_NUM.match(args[0][1])
        n = int(args[0][1][1:-1]) if br else _int_tok(args[0])
        quoted = sum(1 for t in args[1:3] if t[0] == "s")
        if n is not None and quoted >= (2 if do == "type" else 1):   # type 24 "Search" "text": field name, then text
            num_hint, args = n, args[1:]
        elif br:
            args[0] = ("w", args[0][1][1:-1])
    drag_names = {}  # type: Dict[str, Any]
    if do == "drag" and any(t[0] == "s" for t in args):
        # `drag [29] "contract.pdf" to [33] "Documents"`, the way the history
        # prints one, or `drag "contract.pdf" to "Documents"`. The names are
        # the ends (numbers move, names do not); a number says which one was
        # meant when the name is not enough.
        cleaned, past_to = [], False
        for t in args:
            if t[0] == "w" and _BRACKET_NUM.match(t[1]):
                t = ("w", t[1][1:-1])
            if t[0] == "w" and t[1].lower() == "to":
                past_to = True
            if t[0] == "s":
                k = "to_name" if past_to else "target_name"
                if k in drag_names or not str(t[1]).strip():
                    raise InvalidAction("drag needs 'N to M'")
                drag_names[k] = t[1]
                if not (cleaned and cleaned[-1][0] == "w" and _int_tok(cleaned[-1]) is not None):
                    cleaned.append(("w", "-1"))   # no number given: the name alone finds it
                continue
            cleaned.append(t)
        args = cleaned
    raw = {"do": do}  # type: Dict[str, Any]
    raw.update(drag_names)
    if args and args[-1][0] == "w" and args[-1][1].lower() in _RISK_MARK:
        raw["risk"] = _RISK_MARK[args.pop()[1].lower()]
    if do in _CLICK_KINDS + ("press",) and len(args) >= 2 and args[-1][0] == "w" and \
            _int_tok(args[-1]) is None and _mods_of(args[-1][1]):
        # "click 30 cmd": the modifier after the target
        tail_mods = _mods_of(args.pop()[1]) or []
        mods = (mods or []) + [m for m in tail_mods if m not in (mods or [])]
    if mods:
        if do == "press":
            do = raw["do"] = "click"
        raw["modifiers"] = mods
    ints = [_int_tok(t) for t in args]

    def target_from(k: int) -> int:
        """Consume a target at args[k]: an index, or two numbers as a point."""
        if k < len(args) and ints[k] is not None:
            if k + 1 < len(args) and ints[k + 1] is not None:
                raw["target"] = {"x": ints[k], "y": ints[k + 1]}
                return k + 2
            raw["target"] = ints[k]
            return k + 1
        return k

    if do == "press" and len(args) == 1 and args[0][0] == "w" and ints[0] is None and \
            "+" in args[0][1] and COMBO_RE.match(normalise_combo(args[0][1])):
        # "press cmd+shift+g": the planner sometimes says press for a
        # shortcut. It is the key command, rated and run as one. A bare key
        # ("Press Return") stays prose: such a line is too often a sentence.
        do = raw["do"] = "key"
        raw["combo"] = normalise_combo(args[0][1])
    elif do in ("press", "click", "double_click", "right_click"):
        k = target_from(0)
        named = _named_target(args) if k == 0 else None
        if named is not None:
            # press "Save", click row "notes.txt": the loop finds the element
            # by its name on the screen as it is when the command runs
            raw["name"] = named[1]
            if named[0]:
                raw["role"] = named[0]
        elif k == 0 or k != len(args):
            raise InvalidAction('%s takes an element\'s number or its name in quotes, like %s 12 or %s "Save" '
                                '(to select text: select "the exact text")' % (word, word, word))
    elif do == "type":
        k = 0
        if args and ints[0] is not None and len(args) >= 2:
            raw["target"] = ints[0]
            k = 1
        elif len(args) == 2 and args[0][0] == "s" and args[1][0] == "s" and args[0][1].strip() and \
                len(args[0][1]) <= 120:
            raw["name"] = args[0][1].strip()      # type "Subject" "Hello": the field by its name
            k = 1
        # `type N ""` clears field N; a bare `type ""` does nothing and is rejected
        if len(args) != k + 1 or args[k][0] != "s" or (args[k][1] == "" and k == 0):
            raise InvalidAction("type needs quoted text")
        raw["text"] = args[k][1]
    elif do == "select":
        k = 0
        if args and ints[0] is not None and len(args) >= 2:
            raw["target"] = ints[0]
            k = 1
        if len(args) == k + 2 and args[k][0] == "s" and ints[k + 1] is not None:
            # select "Kitchen rota" 2: the second place those words are
            raw["occurrence"] = ints[k + 1]
            args = args[:k + 1]
        if len(args) != k + 1 or args[k][0] != "s" or not args[k][1].strip():
            raise InvalidAction('select needs the exact text in quotes: select "the words"')
        raw["text"] = args[k][1]
    elif do == "menu":
        from .menus import split_path
        # menu "File > Compress", or the same without the quotes
        path = split_path(" ".join(str(t[1]) for t in args))
        if not path or len(path) > 3 or (len(path) == 1 and args[0][0] != "s"):
            raise InvalidAction('menu needs a command by name: menu "File > Save"')
        raw["path"] = path
    elif do == "key":
        if len(args) != 1 or args[0][0] != "w":
            raise InvalidAction("key needs one combo")
        combo = normalise_combo(args[0][1])
        if not COMBO_RE.match(combo):
            raise InvalidAction("unsupported key combo")
        raw["combo"] = combo
    elif do == "scroll":
        k = 0
        if args and ints[0] is not None and len(args) >= 2 and ints[1] is None:
            raw["target"] = ints[0]
            k = 1
        if k >= len(args) or args[k][0] != "w" or args[k][1].lower() not in ("up", "down", "left", "right"):
            raise InvalidAction("scroll needs a direction")
        direction = args[k][1].lower()
        amount = 5
        if k + 1 < len(args):
            if ints[k + 1] is None or k + 2 != len(args):
                raise InvalidAction("scroll amount must be a number")
            amount = abs(ints[k + 1]) or 5
        if direction in ("up", "down"):
            raw["dy"] = amount if direction == "down" else -amount
        else:
            raw["dx"] = amount if direction == "right" else -amount
    elif do == "drag":
        k = target_from(0)
        if k == 0 or k >= len(args) or args[k][0] != "w" or args[k][1].lower() != "to":
            raise InvalidAction("drag needs 'N to M'")
        rest = ints[k + 1:]
        if len(rest) == 1 and rest[0] is not None:
            raw["to"] = rest[0]
        elif len(rest) == 2 and None not in rest:
            raw["to"] = {"x": rest[0], "y": rest[1]}
        else:
            raise InvalidAction("drag needs a destination")
    elif do in ("open", "activate"):
        if len(args) != 1 or not str(args[0][1]).strip():
            raise InvalidAction("%s needs one quoted name" % word)
        raw["app"] = str(args[0][1])
    elif do == "goto":
        name = " ".join(str(t[1]) for t in args).strip()
        if not name or len(name) > 400 or any(ch in name for ch in "\n\r\t"):
            raise InvalidAction("goto needs a folder name")
        raw["place"] = name
    elif do == "find":
        q = " ".join(str(t[1]) for t in args).strip()
        if not q or len(q) > 120 or any(ch in q for ch in "\n\r\t"):
            raise InvalidAction('find needs a few words in quotes: find "export as pdf"')
        raw["query"] = q
    elif do == "search":
        q = " ".join(str(t[1]) for t in args).strip()
        if not q or len(re.sub(r"\s+in\s+\"?[~/].*$", "", q)) > 120 or len(q) > 600 or any(ch in q for ch in "\n\r\t"):
            raise InvalidAction('search needs the words to look for in quotes: search "quarterly report"')
        raw["query"] = q
    elif do == "help":
        q = " ".join(str(t[1]) for t in args).strip()
        if not q or len(q) > 120 or any(ch in q for ch in "\n\r\t"):
            raise InvalidAction('help needs a few words in quotes: help "combine pdfs"')
        raw["query"] = q
    elif do == "look":
        q = " ".join(str(t[1]) for t in args).strip()
        if len(q) > 160 or any(ch in q for ch in "\n\r\t"):
            raise InvalidAction('look takes a few words in quotes, or nothing: look "the company logo"')
        raw["query"] = q
    elif do == "show":
        raw["text"] = "\n".join(str(t[1]) for t in args)[:SUMMARY_MAX]
    elif do == "point":
        if not args or ints[0] is None:
            raise InvalidAction('point needs the number of an element and a few words: point 12 "click here"')
        raw["target"] = ints[0]
        raw["text"] = " ".join(str(t[1]) for t in args[1:])[:80]
    elif do == "wait":
        if args and (len(args) != 1 or ints[0] is None):
            raise InvalidAction("wait needs milliseconds")
        raw["ms"] = ints[0] if args else 500
    elif do == "done":
        if len(args) > 1 or (args and args[0][0] != "s"):
            raise InvalidAction("done takes one quoted summary")
        raw["summary"] = args[0][1] if args else ""
    elif do == "ask":
        if len(args) != 1 or args[0][0] != "s":
            raise InvalidAction("ask needs a quoted question")
        raw["question"] = args[0][1]
    if num_hint is not None and "name" in raw:
        raw["num"] = num_hint
    return raw


_BRACKET_NUM = re.compile(r"^\[\d{1,4}\]$")
_TOOL_HEAD = re.compile(r"^(?:\s*(?:<tool_call>|<function=))+", re.I)
_TOOL_TAIL = re.compile(r"(?:\s*(?:</?tool_call>|</function>))+\s*$", re.I)


_LIST_NUM = re.compile(r"^\d{1,2}[.)]\s+(?=[A-Za-z])")
_HTML_TAIL = re.compile(r"\s*<!--.*?-->\s*$")
_ANGLED = re.compile(r"^<\s*([A-Za-z_]+\b[^<>]*?)\s*>$")
_ON_NUMBER = re.compile(r"^(press|click|dclick|rclick|double_click|right_click)\s+on\s+(?=[\[#(]?\d)", re.I)
_DONE_LOOSE = re.compile(r"^done\s*[\u2014\u2013:-]+\s*([^\s\"\u201c].*)$")


def _spelled(s: str) -> str:
    """A command as planners also write it, put the way the grammar has it: "1. click 12",
    "double-click 23", "click on 12", "<key return>", a trailing HTML
    comment, and `done - what was done` with no quotes. Anything else is returned as it is."""
    s = _HTML_TAIL.sub("", s).strip()
    m = _ANGLED.match(s)
    if m and m.group(1).split(None, 1)[0].lower() in _CMD_WORDS:
        s = m.group(1)
    s = _LIST_NUM.sub("", s, 1)
    low = s[:13].lower()
    if low.startswith(("double-click", "double click")):
        s = "dclick" + s[12:]
    elif low.startswith(("right-click", "right click")):
        s = "rclick" + s[11:]
    s = _ON_NUMBER.sub(lambda mm: mm.group(1) + " ", s, 1)
    # "press return" stays a sentence (a page says it too): the key command is `key return`
    m = _DONE_LOOSE.match(s)       # lower case only: "Done - now the chart" is a sentence
    if m:
        return 'done "%s"' % m.group(1).strip().replace('"', "'")
    return s


def working_of(text: Any, max_lines: int = 16, max_chars: int = 900) -> Optional[str]:
    """What the planner worked out on paper before its command: rows it sorted, figures it
    added up. The lines of a reply before its first command line, when there are three or
    more (one or two are its status sentence). Its next look will not show them, so they
    are kept for it."""
    if not isinstance(text, str):
        return None
    out = []  # type: List[str]
    for line in text.splitlines():
        s = line.strip()
        if not s or _FENCE_LINE.match(s):
            continue
        try:
            parse_command_line(s)
            break
        except InvalidAction:
            out.append(one_line(s, 160))
    if len(out) < 3:
        return None
    return "\n".join(out[:max_lines])[:max_chars]


_BREAK_AFTER = re.compile(r"(?<=\")\s*</?br\s*/?>", re.I)
_MARKUP_TAIL = re.compile("(?:\\s*</?\uff5c+[^<>\"]{0,60}>)+$")


def parse_command_line(line: str) -> List[Dict[str, Any]]:
    """Raw action dicts for one line of commands. Raises InvalidAction when the
    line is anything else (prose, JSON, a code fence): every command on the
    line has to parse, so a sentence that merely starts with a command word is
    not mistaken for one."""
    s = line.strip()
    if "br" in s and "<" in s:
        # `look "the file list"</br>Actually: activate ...`: a second thought after a finished command. The
        # command stands, the rest is not one.
        s = _BREAK_AFTER.split(s, 1)[0].strip()
    if "\uff5c" in s:
        # DeepSeek's own tool-call markup, left at the end of a plain command or on a line of its own:
        # `look "the top result"</\uff5cDSML\uff5c parameter>`
        s = _MARKUP_TAIL.sub("", s).strip()
    if "<" in s:
        # tool-call wrappers some models leak around a plain command:
        # `<function=open "Notes"<tool_call>` is the command open "Notes"
        # (only at the ends of the line: text inside the quotes is the user's)
        s2 = _TOOL_HEAD.sub("", s)
        fn = "<function=" in s[:len(s) - len(s2)].lower()
        s = _TOOL_TAIL.sub("", s2).strip()
        if fn and s.endswith(">"):
            s = s[:-1].strip()
    if s.startswith("`") and s.endswith("`") and len(s) > 2 and not s.startswith("```"):
        s = s.strip("`").strip()
    if s[:2] in ("- ", "* ", "> "):
        s = s[2:].strip()
    s = _spelled(s)
    if not s or s[0] in "{[" or _FENCE_LINE.match(s):
        raise InvalidAction("not a command line")
    cmds = _cmd_tokens(s)
    if not cmds or len(cmds) > 4 * MAX_COMMANDS_PER_REPLY:
        raise InvalidAction("not a command line")
    out = []  # type: List[Dict[str, Any]]
    for c in cmds:
        if len(out) >= MAX_COMMANDS_PER_REPLY:
            # A longer line is still a command line: the first ones run, and
            # the planner is told where it was cut.
            out.append({"do": "_rejected", "text": _cmd_text(c)[:120],
                        "why": "one reply runs at most %d commands; look at the screen and send the rest"
                               % MAX_COMMANDS_PER_REPLY})
            break
        try:
            out.append(_one_command(c))
        except InvalidAction as e:
            if not out:
                raise     # the first command decides whether this is a command line
            # The commands before this one stand. The loop runs them, then
            # tells the planner which one it could not read.
            out.append({"do": "_rejected", "text": _cmd_text(c)[:120], "why": str(e)})
            break
    return out


def why_not_a_command(body: str) -> Optional[str]:
    """For a reply with no line that runs: the first line that starts with a
    command word, and why it does not parse."""
    for line in body.splitlines():
        s = line.strip().strip("`").strip()
        if not s:
            continue
        try:
            cmds = _cmd_tokens(s)
        except InvalidAction:
            continue
        if not cmds or cmds[0][0][0] != "w":
            continue
        if cmds[0][0][1].lower().rstrip(":").rpartition("+")[2] not in _CMD_WORDS:
            continue
        try:
            _one_command(cmds[0])
        except InvalidAction as e:
            return "`%s` is not valid: %s" % (_cmd_text(cmds[0])[:80], e)
    return None


# A whole line that only says the goal is met, as a planner writes it when it
# forgets the command: "# Goal Achieved", "Task complete.", "All done."
_PROSE_DONE = re.compile(
    r"^[#>*_\s]*(?:the\s+)?(?:(?:goal|task|job|request)\s+(?:is\s+|has\s+been\s+|was\s+)?(?:now\s+)?"
    r"(?:achieved|accomplished|complete|completed|done|finished)|all\s+done|finished)[\s*_.!]*$", re.I)


def prose_done(line: str) -> bool:
    """True for a short line that says nothing but that the goal is met."""
    return len(line) <= 60 and bool(_PROSE_DONE.match(line.strip()))


def done_from_prose(lines: List[str]) -> Dict[str, Any]:
    """The done action for a reply that said so in prose. The summary is the
    first other sentence it wrote, if any."""
    rest = [re.sub(r"^[#>*_\s-]+|[*_\s]+$", "", l) for l in lines if l.strip() and not prose_done(l)]
    return {"do": "done", "summary": (rest[0][:200] if rest and rest[0] else "Done.")}


def parse_command_text(body: str) -> Tuple[Optional[str], List[Dict[str, Any]]]:
    """First command line in a reply; any prose before it is the status line.
    A reply with no command at all that says in so many words that the goal
    is met is the done command."""
    said = []  # type: List[str]
    prose = []  # type: List[str]
    for line in body.splitlines():
        s = line.strip()
        if not s or _FENCE_LINE.match(s):
            continue
        try:
            acts = parse_command_line(s)
        except InvalidAction:
            prose.append(s)
            if len(said) < 3:
                said.append(s)
            continue
        return (" ".join(said)[:300] or None), acts
    if any(prose_done(p) for p in prose):
        return None, [done_from_prose(prose)]
    return None, []


_OPEN_FENCE = re.compile(r"^```[A-Za-z0-9_-]*[ \t]*\n?")


def json_body(body: str) -> Optional[str]:
    """The reply as JSON text when, after leading whitespace and an optional
    opening code fence, it starts with ``{`` or ``[``; otherwise None. JSON
    anywhere else in a reply (quoted from the screen inside prose, say) is
    never taken as an action."""
    s = body.strip()
    m = _OPEN_FENCE.match(s)
    if m:
        s = s[m.end():].lstrip()
        if s.endswith("```"):
            s = s[:-3].rstrip()
    if s[:1] in ("{", "["):
        return s
    return None


def parse_reply(text: str) -> Tuple[Optional[str], List[Dict[str, Any]]]:
    """Return (say, raw action dicts) from a planner reply: a JSON reply (the
    whole reply is a JSON object or array, optionally fenced), else the first
    line of commands. UI-TARS style strings are not read here; the loop calls
    parse_uitars for screen models that answer in that format. Raises
    InvalidAction if nothing usable."""
    if not text or not text.strip():
        raise InvalidAction("empty reply")
    body = re.sub(r"<think>.*?</think>", "", text, flags=re.S)
    if "<think>" in body:
        body = body.split("<think>")[0]
    js = json_body(body)
    if js is not None:
        try:
            obj, _ = json.JSONDecoder().raw_decode(js)
        except ValueError:
            raise InvalidAction("reply is not valid JSON: %r" % js[:160])
        if isinstance(obj, dict):
            say, acts = split_reply(obj)
        elif isinstance(obj, list):
            say, acts = None, [a for a in obj if isinstance(a, dict)]
        else:
            say, acts = None, []
        if acts:
            return say, acts
        raise InvalidAction("no actions in JSON reply: %r" % js[:160])
    say, acts = parse_command_text(body)
    if acts:
        return say, acts
    raise InvalidAction("no command line in reply: %r" % body.strip()[:160])


def split_reply(obj: Dict[str, Any]) -> Tuple[Optional[str], List[Dict[str, Any]]]:
    say = obj.get("say") if isinstance(obj.get("say"), str) else None
    acts = obj.get("actions")
    if isinstance(acts, dict):
        acts = [acts]
    if acts is None and isinstance(obj.get("action"), (dict, list)):
        acts = obj["action"] if isinstance(obj["action"], list) else [obj["action"]]
    if acts is None and ("do" in obj or "action" in obj and isinstance(obj.get("action"), str)):
        acts = [obj]
    if not isinstance(acts, list):
        acts = []
    return say, [a for a in acts if isinstance(a, dict)]


# ---------------------------------------------------------------------------
# strict validation
# ---------------------------------------------------------------------------

def _num(v, name):
    if isinstance(v, bool) or not isinstance(v, (int, float)):
        try:
            return float(str(v).strip())
        except (TypeError, ValueError):
            raise InvalidAction("%s must be a number" % name)
    return float(v)


def _point(v, name="target") -> Tuple[float, float]:
    if isinstance(v, dict) and "x" in v and "y" in v:
        x, y = _num(v["x"], name + ".x"), _num(v["y"], name + ".y")
    elif isinstance(v, (list, tuple)) and len(v) == 2:
        x, y = _num(v[0], name), _num(v[1], name)
    else:
        raise InvalidAction("%s must be a candidate index or {x,y}" % name)
    if not (0 <= x <= 1000 and 0 <= y <= 1000):
        raise InvalidAction("%s point outside 0..1000" % name)
    return (x, y)


KEY_NAMES = {"plus": "+", "equals": "=", "equal": "=", "minus": "-", "hyphen": "-", "dash": "-",
             "comma": ",", "period": ".", "dot": ".", "fullstop": ".", "slash": "/",
             "backslash": "\\", "semicolon": ";", "quote": "'", "apostrophe": "'",
             "backtick": "`", "grave": "`", "greater": ">", "greaterthan": ">", "less": "<",
             "lessthan": "<", "leftbracket": "[", "rightbracket": "]", "lbracket": "[",
             "rbracket": "]", "question": "?", "questionmark": "?", "spacebar": "space",
             "del": "delete", "ret": "return"}
# a character that needs shift on the keyboard, and the key it is on
SHIFTED_KEYS = {"+": "=", ">": ".", "<": ",", "?": "/", "{": "[", "}": "]", ":": ";", "_": "-",
                "|": "\\", "~": "`"}


def normalise_combo(combo: str) -> str:
    parts = [p.strip().lower() for p in re.split(r"[+\-](?=.)|\s+", combo.strip()) if p.strip()]
    if not parts and combo.strip() in ("+", "-"):
        parts = [combo.strip()]
    parts = [MOD_NAMES.get(p, p) for p in parts]
    parts = [KEY_NAMES.get(p, p) for p in parts]
    if parts and parts[-1] in SHIFTED_KEYS:
        # "cmd+plus", "cmd+shift+greater": the key the character is on, with shift
        mods = parts[:-1] + ([] if "shift" in parts[:-1] else ["shift"])
        parts = mods + [SHIFTED_KEYS[parts[-1]]]
    return "+".join(parts)


def validate(raw: Dict[str, Any], ob: Observation) -> Action:
    do = raw.get("do", raw.get("action", raw.get("type_", None)))
    if not isinstance(do, str):
        raise InvalidAction("missing 'do'")
    do = do.strip().lower()
    # `select` with text names text to select; without it, it is the old
    # word some planners use for a click on an element.
    if not (do == "select" and isinstance(raw.get("text"), str)):
        do = ALIASES.get(do, do)
    if do == "_rejected":
        raise InvalidAction("%s (%s)" % (raw.get("text") or "that command", raw.get("why") or "not a command"))
    if do not in KINDS:
        raise InvalidAction("unknown action %r" % do)
    a = Action(do)
    a.raw = raw
    mods = raw.get("modifiers")
    if mods:
        if do == "press":
            do = a.do = "click"
        if do not in _CLICK_KINDS or not isinstance(mods, (list, tuple)) or \
                any(m not in ("cmd", "shift", "alt", "ctrl") for m in mods):
            raise InvalidAction("a held key goes on a click: click N cmd")
        a.mods = tuple(mods)
    if do == "drag":
        for k_name, k_idx in (("target_name", "target"), ("to_name", "to")):
            if isinstance(raw.get(k_name), str):
                raw = dict(raw)
                raw[k_idx] = _named_idx(ob, raw[k_name], raw.get(k_idx))
    tgt = raw.get("target", raw.get("element", raw.get("index")))
    if tgt is not None and tgt != "":
        if isinstance(tgt, bool):
            raise InvalidAction("bad target")
        if isinstance(tgt, (int, float)) or (isinstance(tgt, str) and tgt.strip().lstrip("[").rstrip("]").isdigit()):
            idx = int(float(str(tgt).strip().lstrip("[").rstrip("]")))
            if idx not in ob.by_idx:
                raise InvalidAction("target %d is not in the element list" % idx)
            a.target = idx
        else:
            a.point = _point(tgt)
    risk = raw.get("risk")
    if risk is not None:
        if risk not in ("low", "medium", "high"):
            raise InvalidAction("risk must be low|medium|high")
        a.risk = risk
    if isinstance(raw.get("summary"), str):
        a.summary = raw["summary"][:SUMMARY_MAX]
    if do == "menu":
        p = raw.get("path")
        if isinstance(p, str):
            from .menus import split_path
            p = split_path(p)
        if not isinstance(p, list) or not 1 <= len(p) <= 3 or \
                any(not isinstance(x, str) or not x.strip() or len(x) > 200 for x in p):
            raise InvalidAction('menu needs a command by name: menu "File > Save"')
        a.path = [x.strip() for x in p]
    elif do in ("press", "click", "double_click", "right_click"):
        if a.target is None and a.point is None:
            raise InvalidAction("%s needs a target" % do)
    elif do == "select":
        t = raw.get("text")
        if not isinstance(t, str) or not t.strip() or len(t) > 500 or a.point is not None:
            raise InvalidAction('select needs the exact text in quotes, up to 500 characters')
        a.text = t
        occ = raw.get("occurrence")
        if occ is not None:
            if isinstance(occ, bool) or not isinstance(occ, int) or not 1 <= occ <= 200:
                raise InvalidAction('the number after the text says which one: select "the words" 2')
            a.occurrence = occ
        if a.target is None:
            # the field with the keyboard, or the one text area there is
            f = ob.focused()
            areas = [c for c in ob.candidates if c.role == "AXTextArea" and not c.secure]
            pick = f if (f is not None and f.is_text and not f.secure) else (areas[0] if len(areas) == 1 else None)
            if pick is None:
                raise InvalidAction('select needs a text field: select N "the exact text"')
            a.target = pick.idx
        c = ob.by_idx[a.target]
        if not c.is_text or c.secure:
            raise InvalidAction("select works in a text field or document, not on element %d" % a.target)
    elif do == "type":
        t = raw.get("text", raw.get("content"))
        if not isinstance(t, str) or (t == "" and a.target is None):
            raise InvalidAction("type needs non-empty text")
        if len(t) > 2000:
            raise InvalidAction("type text over 2000 characters")
        a.text = t
    elif do == "key":
        c = raw.get("combo", raw.get("key", raw.get("keys")))
        if isinstance(c, list):
            c = "+".join(str(x) for x in c)
        if not isinstance(c, str) or not c.strip():
            raise InvalidAction("key needs combo")
        c = normalise_combo(c)
        if not COMBO_RE.match(c):
            raise InvalidAction("unsupported key combo %r" % c)
        a.combo = c
    elif do == "scroll":
        a.dx = int(_num(raw.get("dx", 0) or 0, "dx"))
        a.dy = int(_num(raw.get("dy", 0) or 0, "dy"))
        if a.dx == 0 and a.dy == 0:
            d = str(raw.get("direction", "down")).lower()
            a.dy = {"down": 5, "up": -5}.get(d, 0)
            a.dx = {"right": 5, "left": -5}.get(d, 0)
        a.dx = max(-50, min(50, a.dx))
        a.dy = max(-50, min(50, a.dy))
    elif do == "drag":
        if a.target is None and a.point is None:
            raise InvalidAction("drag needs a target (start)")
        to = raw.get("to")
        if to is None and (raw.get("dx") or raw.get("dy")):
            a.dx = int(_num(raw.get("dx", 0) or 0, "dx"))
            a.dy = int(_num(raw.get("dy", 0) or 0, "dy"))
        elif isinstance(to, (int, float)) and not isinstance(to, bool):
            if int(to) not in ob.by_idx:
                raise InvalidAction("drag destination %s is not in the element list" % to)
            a.to = int(to)
        elif to is not None:
            a.to = _point(to, "to")
        else:
            raise InvalidAction("drag needs 'to' or dx/dy")
    elif do in ("open", "activate"):
        app = raw.get("app", raw.get("text", raw.get("url", raw.get("path"))))
        if not isinstance(app, str) or not app.strip():
            raise InvalidAction("%s needs app" % do)
        if len(app.strip()) > 2000 or any(ch in app for ch in "\r\n\x00"):
            raise InvalidAction("%s target must be one line" % do)
        from .risk import normalise_target
        try:
            a.app = normalise_target(app.strip())
        except ValueError as e:
            raise InvalidAction("%s: %s" % (do, e))
    elif do == "wait":
        a.ms = int(max(0, min(5000, _num(raw.get("ms", 500) or 500, "ms"))))
    elif do == "done":
        s = raw.get("summary", raw.get("text", ""))
        a.summary = s[:SUMMARY_MAX] if isinstance(s, str) else ""
    elif do == "ask":
        q = raw.get("question", raw.get("text", ""))
        if not isinstance(q, str) or not q.strip():
            raise InvalidAction("ask needs a question")
        a.question = q.strip()[:300]
    return a


# ---------------------------------------------------------------------------
# execution
# ---------------------------------------------------------------------------

def _named_idx(ob: Observation, name: str, hint: Any) -> int:
    """The element a drag names. The number given with it stands when it still
    carries that name; otherwise the name finds it."""
    from .observe import _norm_name, find_named
    want = _norm_name(name)
    h = hint if isinstance(hint, int) and not isinstance(hint, bool) and hint in ob.by_idx else None
    if h is not None:
        lab = _norm_name(ob.by_idx[h].label)
        if want and (lab.startswith(want) or want.startswith(lab.split(" | ")[0]) and lab):
            return h
    one, same = find_named(ob, name)
    if one is not None:
        return one.idx
    if h is not None and any(c.idx == h for c in same):
        return h
    if same:
        raise InvalidAction('%d elements are named "%s": use the number of the one you mean' % (len(same), one_line(name, 60)))
    raise InvalidAction('nothing on the screen is named "%s"' % one_line(name, 60))


class Grounded(object):
    __slots__ = ("cand", "x", "y", "via", "by_hand")

    def __init__(self, cand: Optional[Candidate], x: Optional[float], y: Optional[float], via: str):
        self.cand, self.x, self.y, self.via = cand, x, y, via
        self.by_hand = False    # press with a real click: the element's own press action was tried and did nothing


def _editor_over(send, c: Optional[Candidate], ob: Observation) -> Optional[bool]:
    """Whether the keyboard is in a text editor lying over element c. An app can put its
    own editor over a field once it is clicked (a form field in a PDF, a spreadsheet cell
    being edited): the field never reports focus, the editor does. None when the helper
    cannot say."""
    pid = (ob.app or {}).get("pid") if isinstance(ob.app, dict) else None
    try:
        k = send("keyboard", {"pid": pid} if pid else {})
    except (BadRequest, NotPermitted, NotFound, DeskdTimeout):
        return None
    if not isinstance(k, dict) or "text" not in k:
        return None
    f, cf = k.get("frame"), (c.frame if c is not None else None)
    if not k.get("text") or not f or len(f) < 4 or not cf or len(cf) < 4:
        return False
    mid = (f[0] + f[2] / 2.0, f[1] + f[3] / 2.0)
    cmid = (cf[0] + cf[2] / 2.0, cf[1] + cf[3] / 2.0)
    return (cf[0] - 2 <= mid[0] <= cf[0] + cf[2] + 2 and cf[1] - 2 <= mid[1] <= cf[1] + cf[3] + 2) or \
           (f[0] - 2 <= cmid[0] <= f[0] + f[2] + 2 and f[1] - 2 <= cmid[1] <= f[1] + f[3] + 2)


# what holds a picture, a page or a drawing: where inside it a click lands is the point of the click
_AREA_ROLES = ("AXImage", "AXScrollArea", "AXLayoutArea", "AXWebArea", "AXGroup", "AXSplitGroup", "AXCanvas",
               "AXUnknown", "AXWindow")


def _exact_point(a: Action, c: Candidate) -> bool:
    """Whether a command aimed at a point acts at that point, not at the middle of
    the element under it. A drag between two places always does: its ends are the
    corners of what is being selected or moved. A click does when the element is an
    area big enough that its middle is somewhere else altogether."""
    if a.do == "drag" and not isinstance(a.to, int):
        return True
    f = c.frame or [0, 0, 0, 0]
    return c.role in _AREA_ROLES and (f[2] > 200 or f[3] > 200)


def ground(a: Action, ob: Observation) -> Grounded:
    """Resolve the action's target to an element and/or a screen point."""
    if a.target is not None:
        c = ob.by_idx[a.target]
        return Grounded(c, c.center[0], c.center[1], "ax")
    if a.point is not None:
        if ob.frame is None:
            raise InvalidAction("no screen frame to resolve a point against")
        x, y = ob.frame.to_screen(a.point[0], a.point[1])
        snapped = ob.candidate_at(x, y)
        if snapped is not None and _exact_point(a, snapped):
            # a place inside a picture or canvas, or the start of a drag across one: the
            # place itself, not the middle of whatever holds it. The element still goes
            # with it, so the step is rated by what is under the pointer.
            return Grounded(snapped, x, y, "vision")
        if snapped is not None:
            return Grounded(snapped, snapped.center[0], snapped.center[1], "vision")
        return Grounded(None, x, y, "vision")
    return Grounded(None, None, None, "key")


def _editing_inside(c: Candidate, ob: Optional[Observation]) -> Optional[Candidate]:
    """The text field that has the keyboard, when it is `c` itself as found
    by asking the app, or lies inside `c` (the name field of a row being
    renamed). None otherwise."""
    if ob is None or c is None:
        return None
    if c.keyboard and c.is_text and not c.secure:
        return c
    if c.is_text:
        return None
    fx, fy, fw, fh = c.frame
    for f in ob.candidates:
        if f.focused and f.is_text and not f.secure and f.idx != c.idx:
            x, y = f.center
            if fx <= x <= fx + fw and fy <= y <= fy + fh:
                return f
    return None


def _find_app(client, name: str) -> Optional[Dict[str, Any]]:
    try:
        apps = client.call("apps", {}) or []
    except Exception:
        return None
    if isinstance(apps, dict):
        apps = apps.get("apps") or []
    low = name.lower()
    for a in apps:
        if not isinstance(a, dict):
            continue
        if (a.get("name") or "").lower() == low or (a.get("bundle_id") or "").lower() == low:
            return a
    for a in apps:
        if isinstance(a, dict) and low in (a.get("name") or "").lower():
            return a
    return None


# controls that hold a number, not text: keys typed at one would go to whatever has the keyboard
NUMBER_ROLES = frozenset(["AXSlider", "AXIncrementor", "AXValueIndicator", "AXLevelIndicator"])


def _set_number(send, c, text):
    """Give a slider or a stepper the number it should hold. It is set through accessibility and read back;
    an app that keeps what it had gets its knob dragged along the control to where that number lies, once
    more if the first drag lands short; and when neither moved it, that is said, never reported as done.
    Returns (result, via)."""
    try:
        want = float(str(text).strip().replace(",", "."))
    except ValueError:
        raise BadRequest('element %d holds a number, so give it one, like type %d "3.5"' % (c.idx, c.idx), "not_a_number")
    try:
        res = send("ax_set_value", {"id": c.id, "value": want}) or {}
    except (BadRequest, NotPermitted):
        res = {}
    if not isinstance(res, dict):
        res = {}
    if res.get("applied") is True:
        return {"ok": True}, "ax"
    lo, hi, cur = res.get("min"), res.get("max"), res.get("value")
    fr = list(c.frame or [])
    if None in (lo, hi, cur) or len(fr) != 4 or hi <= lo or max(fr[2], fr[3]) < 40:
        raise BadRequest("element %d did not take %s%s. Drag its knob to where that value lies instead"
                         % (c.idx, text, "" if cur is None else " (it holds %g)" % cur), "not_applied")
    x, y, w, h = fr
    want = min(max(want, lo), hi)
    now = cur
    for _ in range(2):
        a, b = (now - lo) / (hi - lo), (want - lo) / (hi - lo)
        if w >= h:
            p1, p2 = [x + a * w, y + h / 2.0], [x + b * w, y + h / 2.0]
        else:                                   # an upright slider has its highest value at the top
            p1, p2 = [x + w / 2.0, y + h - a * h], [x + w / 2.0, y + h - b * h]
        send("drag", {"from": p1, "to": p2, "duration_ms": 400})
        time.sleep(0.15)
        try:
            now = (send("ax_value", {"id": c.id}) or {}).get("value")
        except (BadRequest, NotPermitted):
            now = None
        if now is None:
            break
        if abs(now - want) <= (hi - lo) * 0.02:
            return {"ok": True}, "drag"
    raise BadRequest("element %d holds %s after its knob was dragged, not %s" % (c.idx, "an unknown value" if now is None else "%g" % now, text),
                     "not_applied")


def app_called(name: str, names) -> Optional[str]:
    """The one app in `names` that people would call `name`: its exact name, or else the only one
    whose name has those words in it ("Chrome" is Google Chrome). None when none or several do."""
    want = name.lower().split()
    if not want:
        return None
    for n in names:
        if isinstance(n, str) and n.lower().split() == want:
            return n
    found = set()
    for n in names:
        words = n.lower().split() if isinstance(n, str) else []
        if any(words[i:i + len(want)] == want for i in range(len(words) - len(want) + 1)):
            found.add(n)
    return found.pop() if len(found) == 1 else None


def installed_app_names() -> List[str]:
    out = []  # type: List[str]
    for d in APP_DIRS:
        try:
            out += [f[:-4] for f in os.listdir(os.path.expanduser(d)) if f.endswith(".app") and not f.startswith(".")]
        except OSError:
            continue
    return out


def _open_params(name: str) -> Dict[str, Any]:
    """`name` has been through risk.normalise_target (validate)."""
    from .risk import URL_RE, normalise_target
    name = normalise_target(name)
    if URL_RE.match(name) and not name.startswith("/"):
        return {"url": name}
    if name.startswith("/"):
        return {"path": name}
    if re.match(r"^[A-Za-z0-9-]+(\.[A-Za-z0-9-]+){2,}$", name):
        return {"bundle_id": name}
    # A plain app name: look for the bundle in the standard application folders.
    fname = name if name.endswith(".app") else name + ".app"
    for d in APP_DIRS:
        p = os.path.join(os.path.expanduser(d), fname)
        if os.path.exists(p):
            return {"path": p}
    called = app_called(name[:-4] if name.endswith(".app") else name, installed_app_names())
    if called and called.lower() + ".app" != fname.lower():
        return _open_params(called)
    return {"path": os.path.join("/Applications", fname)}


def execute(a: Action, g: Grounded, client, guard, ob: Observation) -> Dict[str, Any]:
    """Run one action. `guard()` is called immediately before every input
    request and raises if the step must be abandoned. Returns a dict with
    keys ok, via, preempted, calls."""
    calls = []

    def send(method, params, timeout=None):
        guard()
        calls.append(method)
        return client.call(method, params, timeout=timeout)

    via = g.via
    c = g.cand
    res = None
    if a.mods and a.do in _CLICK_KINDS:
        # a held key changes what the click means (add to a selection, extend
        # it), so it is always a real click at the point, never an AX press
        p = {"x": g.x, "y": g.y, "modifiers": list(a.mods)}
        if a.do == "double_click":
            p["count"] = 2
        elif a.do == "right_click":
            p["button"] = "right"
        res = send("click", p)
    elif a.do in ("press", "click"):
        if c is not None and (c.grid or g.by_hand) and g.x is not None:
            # a spreadsheet cell: its press action is taken and selects nothing (Numbers); a click does.
            # by_hand: this element's own press action was tried on this same screen and nothing came of it
            res = send("click", {"x": g.x, "y": g.y})
            via = "click"
        elif c is not None and c.is_text and c.enabled and (g.x is not None or "AXPress" not in c.actions):
            # Pressing a field is for the keyboard. Ask the app to put it there and read back whether
            # it did: an app can take the request, or a press, and leave the keyboard where it was
            # (toolbar fields), or refuse to be asked at all (form fields in a PDF). What is typed
            # next would land in whatever had the keyboard before. Then click it as a person would.
            try:
                res = send("ax_focus", {"id": c.id})
                via = "ax"
                if (res or {}).get("focused") is False and g.x is not None:
                    res = send("click", {"x": g.x, "y": g.y})
                    via = "click"
            except (BadRequest, NotPermitted):
                res = send("click", {"x": g.x, "y": g.y})
                via = "click"
        elif c is not None and "AXPress" in c.actions and c.enabled:
            try:
                res = send("ax_press", {"id": c.id})
                via = "ax"
            except (BadRequest, NotPermitted):
                res = send("click", {"x": g.x, "y": g.y})
        else:
            res = send("click", {"x": g.x, "y": g.y})
    elif a.do == "double_click":
        if c is not None and c.selected and c.role in ROW_ROLES and \
                any(o.selected and o.role in ROW_ROLES and o.id != c.id for o in ob.candidates):
            # A double click on one of several selected items opens every one
            # of them. The planner named this one, so it is selected on its
            # own first and only it opens.
            send("click", {"x": g.x, "y": g.y})
            time.sleep(0.35)   # past the double-click interval: two separate clicks
        res = send("click", {"x": g.x, "y": g.y, "count": 2})
    elif a.do == "right_click":
        if c is not None and "AXShowMenu" in c.actions:
            try:
                res = send("ax_press", {"id": c.id, "action": "AXShowMenu"})
            except (BadRequest, NotPermitted):
                res = send("click", {"x": g.x, "y": g.y, "button": "right"})
        else:
            res = send("click", {"x": g.x, "y": g.y, "button": "right"})
    elif a.do == "type":
        inner = _editing_inside(c, ob) if c is not None else None
        if inner is not None and "\n" not in a.text:
            # A name is being edited in place (a Finder rename): the keyboard
            # is already in that field, which is not part of the row. Pressing
            # the row would end the edit and the text would go nowhere, so the
            # text goes in at the keyboard, over what the field holds.
            try:
                there = (send("ax_focus", {"id": inner.id}) or {}).get("focused")
            except (BadRequest, NotPermitted):
                there = False
            if there is False:
                raise BadRequest("the name field no longer has the keyboard, so nothing was typed", "focus_failed")
            send("key", {"combo": "cmd+a"})
            res = send("type", {"text": a.text}) if a.text else {"ok": True}
            via = "key"
        elif c is not None and c.grid and g.x is not None:
            send("click", {"x": g.x, "y": g.y})                   # choose the cell, then type into it
            if c.editing or c.focused:
                # A cell already open for editing keeps its text and the click only moves the caret:
                # what is typed would be added to it. If its editor still has the keyboard, type over
                # all of it.
                time.sleep(0.08)
                if _editor_over(send, c, ob) is True:
                    send("key", {"combo": "cmd+a"})
            res = send("type", {"text": a.text}) if a.text else {"ok": True}
            via = "click"
        elif c is not None and c.role in NUMBER_ROLES:
            res, via = _set_number(send, c, a.text)
        elif c is not None and not c.is_text and c.role in ("AXRow", "AXCell", "AXOutline", "AXTable"):
            raise BadRequest('element %d is a row, not a text field, so nothing was typed. To rename it: press it ; '
                             'key return ; type "Name" ; key return' % c.idx, "not_a_field")
        elif c is not None:
            if c.is_text and "\n" not in a.text:
                # `there`: whether the keyboard is known to be in this field.
                # An app can accept a focus request and leave the keyboard
                # where it was (toolbar fields do); keys sent then would land
                # in whatever had it, over whatever is selected there.
                try:
                    there = (send("ax_focus", {"id": c.id}) or {}).get("focused")
                except (BadRequest, NotPermitted):
                    there = False
                if there is False and g.x is not None:
                    send("click", {"x": g.x, "y": g.y})           # put it there the way a person does
                    try:
                        there = (send("ax_focus", {"id": c.id}) or {}).get("focused")
                    except (BadRequest, NotPermitted):
                        there = False
                    if there is not True:
                        time.sleep(0.08)
                        there = _editor_over(send, c, ob)          # the app's own editor, over the field
                    if there is not True:
                        raise BadRequest("the field did not take the keyboard, so nothing was typed", "focus_failed")
                    send("key", {"combo": "cmd+a"})
                    res = send("type", {"text": a.text}) if a.text else {"ok": True}
                    via = "click"
                elif there is False:
                    raise BadRequest("the field did not take the keyboard, so nothing was typed", "focus_failed")
                else:
                    kept = None
                    try:
                        res = send("ax_set_value", {"id": c.id, "value": a.text})
                        via = "ax"
                        kept = (res or {}).get("applied") if isinstance(res, dict) else None
                    except (BadRequest, NotPermitted):
                        res = send("type", {"text": a.text}) if a.text else {"ok": False}
                    if kept is False:
                        # The app took the text and kept what it had (a cell's editor does). With the
                        # keyboard known to be in the field, type over what it holds; else nothing
                        # was typed, and saying so beats reporting text that is not there.
                        if there is not True and g.x is not None:
                            send("click", {"x": g.x, "y": g.y})
                            time.sleep(0.08)
                            there = _editor_over(send, c, ob)
                        if there is not True:
                            raise BadRequest("the field did not keep the text, so nothing was typed", "not_applied")
                        send("key", {"combo": "cmd+a"})
                        res = send("type", {"text": a.text}) if a.text else {"ok": True}
                        via = "key"
            else:
                if "AXPress" in c.actions:
                    send("ax_press", {"id": c.id})
                else:
                    try:
                        send("ax_focus", {"id": c.id})
                    except (BadRequest, NotPermitted):
                        send("click", {"x": g.x, "y": g.y})
                res = send("type", {"text": a.text}) if a.text else {"ok": True}
        elif g.x is not None:
            send("click", {"x": g.x, "y": g.y})
            res = send("type", {"text": a.text})
        else:
            res = send("type", {"text": a.text})
            via = "key"
    elif a.do == "select":
        # The helper finds the text in the field's whole value and selects it,
        # or selects nothing and says why (not there, there several times).
        sp = {"id": c.id, "text": a.text}
        if a.occurrence:
            sp["occurrence"] = a.occurrence
        res = send("ax_select_text", sp)
        if isinstance(res, dict) and res.get("selected") is False:
            raise BadRequest("the app did not take the selection", "select_failed")
        via = "ax"
    elif a.do == "menu":
        # The loop resolved the path against the app's menu bar and the gate
        # rated the real title; `exact` makes the helper press that item or
        # nothing.
        pid = (ob.app or {}).get("pid")
        res = send("menu_press", {"pid": pid, "path": list(a.path or []), "expect_pid": pid,
                                  "exact": True})
        via = "menu"
    elif a.do == "key":
        res = send("key", {"combo": a.combo})
        via = "key"
    elif a.do == "scroll":
        x, y = (g.x, g.y) if g.x is not None else (None, None)
        if x is None:
            wf = (ob.window or {}).get("frame")
            if isinstance(wf, list) and len(wf) == 4:
                x, y = wf[0] + wf[2] / 2.0, wf[1] + wf[3] / 2.0
            elif ob.frame is not None:
                x, y = ob.frame.to_screen(500, 500)
            else:
                x, y = 0.0, 0.0
        res = send("scroll", {"x": x, "y": y, "dx": a.dx, "dy": a.dy})
    elif a.do == "drag":
        if isinstance(a.to, int):
            tc = ob.by_idx[a.to]
            tx, ty = tc.center
        elif a.to is not None:
            if ob.frame is None:
                raise InvalidAction("no screen frame to resolve the drag destination")
            tx, ty = ob.frame.to_screen(a.to[0], a.to[1])
        else:
            # dx/dy are in screen points
            tx, ty = g.x + a.dx, g.y + a.dy
        dp = {"from": [g.x, g.y], "to": [tx, ty], "duration_ms": 400}
        if isinstance(a.to, int):
            # onto another element: a drag and drop. The app needs a moment
            # to pick the item up and a moment over the place it is dropped.
            dp.update(hold_ms=150, dwell_ms=250)
        res = send("drag", dp)
    elif a.do == "open":
        try:
            res = send("open", _open_params(a.app))
        except NotFound:
            # An app that is running but not in the usual folders. "open Finder" was looked for in
            # /Applications and failed all five times it was sent: bring the running one forward.
            info = None if a.app.startswith(("/", "~")) or "://" in a.app else _find_app(client, a.app)
            if not (info and info.get("pid") and (info.get("name") or "").lower() == a.app.lower()):
                raise
            res = send("activate", {"pid": info["pid"]})
        via = "key"
    elif a.do == "activate":
        info = _find_app(client, a.app)
        if info and info.get("pid"):
            res = send("activate", {"pid": info["pid"]})
        elif info and info.get("bundle_id"):
            res = send("activate", {"bundle_id": info["bundle_id"]})
        else:
            # not running: opening it is the general way to bring it forward
            res = send("open", _open_params(a.app))
        via = "key"
    res = res or {}
    return {"ok": True, "via": via, "preempted": bool(res.get("preempted")), "calls": calls}
