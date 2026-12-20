"""Action schema: tolerant parsing, strict validation, execution through deskd.

The vocabulary is a set of general primitives. Nothing here knows about any
particular app."""

import json
import os
import re
import time
from typing import Any, Dict, List, Optional, Tuple

from .deskd_client import NotFound, BadRequest, NotPermitted
from .observe import Candidate, Observation, one_line

KINDS = ("press", "click", "double_click", "right_click", "type", "key", "scroll", "drag",
         "open", "activate", "wait", "done", "ask")
INPUT_KINDS = frozenset(["press", "click", "double_click", "right_click", "type", "key",
                         "scroll", "drag", "open", "activate"])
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
MOD_NAMES = {"command": "cmd", "control": "ctrl", "option": "alt", "opt": "alt", "esc": "escape",
             "enter": "return", "backspace": "delete", "pgup": "pageup", "pgdn": "pagedown"}


class InvalidAction(Exception):
    pass


class Refused(Exception):
    """The pilot will not perform this action at all (secure field, system
    permission prompt)."""


class Action(object):
    __slots__ = ("do", "target", "point", "text", "combo", "dx", "dy", "app", "ms", "summary",
                 "question", "risk", "to", "raw")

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
        if self.do == "key":
            return "key %s" % self.combo
        if self.do in ("open", "activate"):
            return "%s %s" % (self.do, self.app)
        if self.do == "scroll":
            return "scroll%s dx=%s dy=%s" % (t, self.dx, self.dy)
        if self.do == "wait":
            return "wait %sms" % self.ms
        if self.do == "done":
            return "done: %s" % (self.summary or "")
        if self.do == "ask":
            return "ask: %s" % (self.question or "")
        return "%s%s" % (self.do, t)

    def key(self) -> str:
        return "%s|%s|%s|%s|%s" % (self.do, self.target, self.point, self.combo,
                                    (self.text or "")[:80])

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
              # expanded by the loop into the go-to-folder keys before anything runs
              "goto": "goto", "go_to": "goto"}
_RISK_MARK = {"!high": "high", "!medium": "medium", "!low": "low"}
_INT_RE = re.compile(r"^[\[#(]?(-?\d+)[\])]?[,.]?$")
_POINT_TOK = re.compile(r"^[\[(]?(-?\d+),(-?\d+)[\])]?[,.]?$")
# The prompt tells the model to join at most this many commands in one reply.
MAX_COMMANDS_PER_REPLY = 8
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
                if line[j] == '"':
                    break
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


def _one_command(toks: List[Tuple[str, Any]]) -> Dict[str, Any]:
    if not toks or toks[0][0] != "w":
        raise InvalidAction("not a command")
    word = toks[0][1].lower().rstrip(":")
    do = _CMD_WORDS.get(word)
    if do is None:
        raise InvalidAction("not a command")
    args = []  # type: List[Tuple[str, Any]]
    for t in toks[1:]:
        m = _POINT_TOK.match(t[1]) if t[0] == "w" else None
        if m:                       # "click 467,520": a point written with a comma
            args += [("w", m.group(1)), ("w", m.group(2))]
        else:
            args.append(t)
    raw = {"do": do}  # type: Dict[str, Any]
    if args and args[-1][0] == "w" and args[-1][1].lower() in _RISK_MARK:
        raw["risk"] = _RISK_MARK[args.pop()[1].lower()]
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
        if k == 0 or k != len(args):
            raise InvalidAction("%s needs an element number" % word)
    elif do == "type":
        k = 0
        if args and ints[0] is not None and len(args) >= 2:
            raw["target"] = ints[0]
            k = 1
        # `type N ""` clears field N; a bare `type ""` does nothing and is rejected
        if len(args) != k + 1 or args[k][0] != "s" or (args[k][1] == "" and k == 0):
            raise InvalidAction("type needs quoted text")
        raw["text"] = args[k][1]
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
    elif do == "wait":
        if len(args) != 1 or ints[0] is None:
            raise InvalidAction("wait needs milliseconds")
        raw["ms"] = ints[0]
    elif do == "done":
        if len(args) > 1 or (args and args[0][0] != "s"):
            raise InvalidAction("done takes one quoted summary")
        raw["summary"] = args[0][1] if args else ""
    elif do == "ask":
        if len(args) != 1 or args[0][0] != "s":
            raise InvalidAction("ask needs a quoted question")
        raw["question"] = args[0][1]
    return raw


def parse_command_line(line: str) -> List[Dict[str, Any]]:
    """Raw action dicts for one line of commands. Raises InvalidAction when the
    line is anything else (prose, JSON, a code fence): every command on the
    line has to parse, so a sentence that merely starts with a command word is
    not mistaken for one."""
    s = line.strip()
    if s.startswith("`") and s.endswith("`") and len(s) > 2 and not s.startswith("```"):
        s = s.strip("`").strip()
    if s[:2] in ("- ", "* ", "> "):
        s = s[2:].strip()
    if not s or s[0] in "{[" or _FENCE_LINE.match(s):
        raise InvalidAction("not a command line")
    cmds = _cmd_tokens(s)
    if not cmds or len(cmds) > MAX_COMMANDS_PER_REPLY:
        raise InvalidAction("not a command line")
    return [_one_command(c) for c in cmds]


def parse_command_text(body: str) -> Tuple[Optional[str], List[Dict[str, Any]]]:
    """First command line in a reply; any prose before it is the status line."""
    said = []  # type: List[str]
    for line in body.splitlines():
        s = line.strip()
        if not s or _FENCE_LINE.match(s):
            continue
        try:
            acts = parse_command_line(s)
        except InvalidAction:
            if len(said) < 3:
                said.append(s)
            continue
        return (" ".join(said)[:300] or None), acts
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


def normalise_combo(combo: str) -> str:
    parts = [p.strip().lower() for p in re.split(r"[+\-](?=.)|\s+", combo.strip()) if p.strip()]
    if not parts and combo.strip() in ("+", "-"):
        parts = [combo.strip()]
    parts = [MOD_NAMES.get(p, p) for p in parts]
    return "+".join(parts)


def validate(raw: Dict[str, Any], ob: Observation) -> Action:
    do = raw.get("do", raw.get("action", raw.get("type_", None)))
    if not isinstance(do, str):
        raise InvalidAction("missing 'do'")
    do = do.strip().lower()
    do = ALIASES.get(do, do)
    if do not in KINDS:
        raise InvalidAction("unknown action %r" % do)
    a = Action(do)
    a.raw = raw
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
        a.summary = raw["summary"][:300]
    if do in ("press", "click", "double_click", "right_click"):
        if a.target is None and a.point is None:
            raise InvalidAction("%s needs a target" % do)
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
        a.summary = s[:300] if isinstance(s, str) else ""
    elif do == "ask":
        q = raw.get("question", raw.get("text", ""))
        if not isinstance(q, str) or not q.strip():
            raise InvalidAction("ask needs a question")
        a.question = q.strip()[:300]
    return a


# ---------------------------------------------------------------------------
# execution
# ---------------------------------------------------------------------------

class Grounded(object):
    __slots__ = ("cand", "x", "y", "via")

    def __init__(self, cand: Optional[Candidate], x: Optional[float], y: Optional[float], via: str):
        self.cand, self.x, self.y, self.via = cand, x, y, via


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
        if snapped is not None:
            return Grounded(snapped, snapped.center[0], snapped.center[1], "vision")
        return Grounded(None, x, y, "vision")
    return Grounded(None, None, None, "key")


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
    if a.do in ("press", "click"):
        if c is not None and "AXPress" in c.actions and c.enabled:
            try:
                res = send("ax_press", {"id": c.id})
                via = "ax"
            except (BadRequest, NotPermitted):
                res = send("click", {"x": g.x, "y": g.y})
        elif c is not None and c.is_text and "AXPress" not in c.actions:
            try:
                res = send("ax_focus", {"id": c.id})
            except (BadRequest, NotPermitted):
                res = send("click", {"x": g.x, "y": g.y})
        else:
            res = send("click", {"x": g.x, "y": g.y})
    elif a.do == "double_click":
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
        if c is not None:
            if c.is_text and "\n" not in a.text:
                try:
                    send("ax_focus", {"id": c.id})
                    res = send("ax_set_value", {"id": c.id, "value": a.text})
                    via = "ax"
                except (BadRequest, NotPermitted):
                    res = send("type", {"text": a.text}) if a.text else {"ok": False}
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
        res = send("drag", {"from": [g.x, g.y], "to": [tx, ty], "duration_ms": 400})
    elif a.do == "open":
        res = send("open", _open_params(a.app))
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
