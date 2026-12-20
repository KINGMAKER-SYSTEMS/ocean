"""The per-Mac notebook: what worked, and what did not, on this Mac.

Nobody writes app recipes by hand. After each task the pilot's own journal is
read back (`learn`) and turned into a few notes:

  recipe   in <app>, for <intent>, this command sequence reached a verified
           result (element numbers replaced by the element's role and name)
  pitfall  in <app>, <command> failed or changed nothing; optionally what
           worked instead

Before the next reply, `Notebook.recall` picks the few notes that fit the app
and the goal and returns them as a short block of text for the planner. A note
is a hint, never an authorization: it does not change the risk gate, and the
text it carries never contains anything typed (typed text becomes
`<from goal>` or `<text>`), file contents, or paths.

Only a task whose result was verified (a benchmark verdict, or the pilot's
own confirmation that the document was written to disk) creates a recipe. An
unverified "done" creates none. A verified failure counts against the
recipes it repeated, and recipes that keep failing fade out.

Python 3.9, standard library only. See NOTEBOOK.md.
"""

import hashlib
import json
import math
import os
import re
import statistics
import tempfile
import threading
import time
from typing import Any, Dict, Iterable, List, Optional, Sequence, Set, Tuple

from .observe import one_line, short_role
from .risk import CRED_FIELD, SECRET_TEXT

# ---------------------------------------------------------------------------
# words
# ---------------------------------------------------------------------------
STOP = frozenset("""a an the and or but if then than so to of in on at by for with from into onto
out up down over under is are was were be been being it its this that these those there here
i me my mine you your yours we our us he she they them his her their please can could would will
shall should may might must do does did done make made let lets just now some any all each every
both either one two new also as about after before again very bit too not no yes ok okay hey
thing things stuff so what which who whom when where why how""".split())
_WORD = re.compile(r"[a-z0-9][a-z0-9']*")
_PATH = re.compile(r"(?:~|/)(?:[^\s/\"']+/)+[^\s\"']*|/Users/\S+|/Volumes/\S+")
_TIME = re.compile(r"\b\d{1,2}:\d{2}(?:\s?[ap]\.?m\.?)?\b", re.I)
_FILEISH = re.compile(r"\S+\.[A-Za-z0-9]{1,5}$")
_QUOTED = re.compile(r"[\u201c\u2018\"']([^\u201d\u2019\"']{1,80})[\u201d\u2019\"']")

CONTENT_ROLES = frozenset(["row", "outlinerow", "cell", "statictext", "image", "heading", "textarea",
                           "outline", "list", "table", "group", "unknown", "webarea"])
SAVED_NOTE = "(the file is on disk, written during this task)"
REAL_DROPS = frozenset(["not found again", "keyboard elsewhere", "changed during review"])

RECIPE_MAX_COMMANDS = 10
# Errors that say the planner picked badly or the person declined, not how
# the app behaves: nothing about the app is learnt from them.
NOT_ABOUT_THE_APP = re.compile(r"^(invalid|declined|target_mismatch|refused|cancel|stopped|interrupted)", re.I)
LABEL_MAX = 40


def stem(w: str) -> str:
    """A light plural/tense folding: invoices -> invoice, tagged -> tag."""
    if len(w) > 4 and w.endswith("ies"):
        return w[:-3] + "y"
    if len(w) > 4 and w.endswith("es") and w[-3] in "sxz" or w.endswith(("ches", "shes")):
        return w[:-2]
    if len(w) > 3 and w.endswith("s") and not w.endswith(("ss", "us", "is", "os")):
        return w[:-1]
    for suf in ("ing", "ed"):
        if len(w) >= len(suf) + 4 and w.endswith(suf):
            w = w[: -len(suf)]
            return w[:-1] if len(w) > 3 and w[-1] == w[-2] else w
    return w


def words(text: Any, fold: bool = True) -> List[str]:
    """Content words of `text`, lower case, stemmed (unless `fold` is
    False), in order, no repeats."""
    s = _TIME.sub(" ", _PATH.sub(" ", str(text or "").lower()))
    out = []  # type: List[str]
    for w in _WORD.findall(s):
        w = w.strip("'")
        if len(w) < 2 or w in STOP or w.isdigit():
            continue
        w = stem(w) if fold else w
        if w not in out:
            out.append(w)
    return out


def _looks_secret(s: Any) -> bool:
    s = str(s or "")
    return bool(s) and bool(SECRET_TEXT.search(s))


# ---------------------------------------------------------------------------
# reading a journal back: one Reply per planner request
# ---------------------------------------------------------------------------
class Cmd(object):
    """One command of a reply, as it ran."""
    __slots__ = ("action", "target", "ok", "error", "ms", "absorbed")

    def __init__(self, action: Dict[str, Any], target: Optional[Dict[str, Any]] = None,
                 ok: bool = True, error: Optional[str] = None, ms: Optional[float] = None):
        self.action = dict(action or {})
        self.target = target or None
        self.ok = ok
        self.error = error
        self.ms = ms
        self.absorbed = 0       # steps a goto was expanded into


class Reply(object):
    """What the planner was shown (one model_request) and what ran after it."""

    def __init__(self, observation: str = "", image: Optional[str] = None, frame: Optional[str] = None):
        self.observation = observation or ""
        self.image = image
        self.frame = frame
        self.app = _front_app(self.observation)
        self.cmds = []           # type: List[Cmd]
        self.say = None          # type: Optional[str]
        self.n_actions = None    # type: Optional[int]
        self.invalid = None      # type: Optional[str]
        self.instant = None      # type: Optional[str]
        self.dropped = False     # an action was dropped (screen moved under it)
        self.interrupted = False # the user or a shutdown ended the reply
        self.type_failed = False
        self.changed_after = None  # type: Optional[bool]  # from the next observation
        self.done = None         # type: Optional[Tuple[bool, str]]
        self.ask = None          # type: Optional[str]
        self.pending_goto = None # type: Optional[Cmd]

    @property
    def failed(self) -> bool:
        return any(not c.ok for c in self.cmds) or self.type_failed

    @property
    def clean(self) -> bool:
        """Ran as sent: parsed, nothing failed or dropped, not cut short."""
        return not (self.invalid or self.failed or self.dropped or self.interrupted)


def _front_app(obs: str) -> Optional[str]:
    m = re.search(r"^Frontmost app: (.*)$", obs or "", re.M)
    return m.group(1).strip() if m else None


def _changed(obs: str) -> Optional[bool]:
    m = re.search(r"^Screen changed since last action: (\w+)", obs or "", re.M)
    if not m:
        return None
    return m.group(1).lower() == "yes"


_GOTO_KEYS = frozenset(["cmd+shift+g", "shift+cmd+g", "cmd+a", "return"])


def _goto_name(desc: str) -> str:
    m = re.search(r'goto\s+"(.*)"', desc or "")
    return m.group(1) if m else ""


def split_replies(rows: Iterable[Dict[str, Any]]) -> List[Reply]:
    """The journal of one task as a list of replies in order."""
    out = []  # type: List[Reply]
    cur = None  # type: Optional[Reply]
    frame = None
    for r in rows:
        k = r.get("kind")
        if k == "frame":
            frame = r.get("file")
            continue
        if k == "model_request":
            obs = r.get("observation") or ""
            if cur is not None:
                cur.changed_after = _changed(obs)
            cur = Reply(obs, r.get("image"), frame)
            frame = None
            out.append(cur)
            continue
        if cur is None:
            if k in ("event", "menu", "goto", "dropped", "model_reply", "instant", "ask", "type_wait"):
                cur = Reply()
                out.append(cur)
            else:
                continue
        if k == "instant":
            cur.instant = r.get("line")
        elif k == "model_reply":
            cur.say = r.get("say")
            if isinstance(r.get("actions"), int):
                cur.n_actions = r["actions"]
            if r.get("invalid"):
                cur.invalid = str(r.get("invalid"))
        elif k == "menu":
            if not r.get("found") or r.get("enabled") is False or r.get("error"):
                err = str(r.get("error") or "")
                why = "was greyed out" if (r.get("found") and r.get("enabled") is False) else \
                    "is not a menu command there" if err in ("", "not_found", "ambiguous") else err
                cur.cmds.append(Cmd({"do": "menu", "path": list(r.get("asked") or [])}, ok=False, error=why))
        elif k == "goto":
            if r.get("found") and r.get("where") != "no_panel":
                c = Cmd({"do": "goto", "place": r.get("name") or ""}, ok=True)
                cur.cmds.append(c)
                cur.pending_goto = c if r.get("where") in ("panel", "panel_unseen", "finder", "other") else None
            elif r.get("where") == "no_panel":
                cur.cmds.append(Cmd({"do": "goto", "place": r.get("name") or ""}, ok=False, error="no panel open"))
        elif k == "dropped":
            if r.get("reason") in REAL_DROPS:
                cur.dropped = True
            else:
                cur.interrupted = True
        elif k == "type_wait":
            if r.get("ok") is False:
                cur.type_failed = True
        elif k == "ask":
            cur.ask = r.get("question")
        elif k == "event":
            ev = r.get("event")
            if ev == "step":
                a = r.get("action") or {}
                ms = (r.get("ms") or {}).get("total") if isinstance(r.get("ms"), dict) else None
                g = cur.pending_goto
                if g is not None:
                    do = a.get("do")
                    if (do == "key" and a.get("combo") in _GOTO_KEYS) or do in ("type", "open", "wait"):
                        g.absorbed += 1
                        if not r.get("ok"):
                            g.ok, g.error = False, r.get("error")
                        if g.ms is not None or ms is not None:
                            g.ms = (g.ms or 0.0) + (ms or 0.0)
                        if (do == "key" and a.get("combo") == "return") or do == "open":
                            cur.pending_goto = None
                        continue
                    cur.pending_goto = None
                if a.get("do") == "goto":
                    a = {"do": "goto", "place": _goto_name(a.get("desc") or "")}
                cur.cmds.append(Cmd(a, r.get("target"), bool(r.get("ok")), r.get("error"), ms))
            elif ev == "task_done":
                cur.done = (bool(r.get("ok")), r.get("summary") or "")
            elif ev == "interrupted":
                cur.interrupted = True
    return out


# ---------------------------------------------------------------------------
# commands in the pilot's language
# ---------------------------------------------------------------------------
_DO_WORD = {"double_click": "dclick", "right_click": "rclick"}


def _q(s: str) -> str:
    return json.dumps(s, ensure_ascii=False)


def command_text(a: Dict[str, Any]) -> Optional[str]:
    """The command line text the planner would have written for action `a`,
    with element numbers. None when it cannot be written back exactly (text
    cut short in the journal, secure text, a drag)."""
    do = a.get("do")
    tgt = a.get("target")
    risk = (" !%s" % a["risk"]) if a.get("risk") in ("high", "medium") else ""
    mods = a.get("modifiers") or []
    txt = a.get("text")
    if txt is not None and (txt == "[secure]" or (len(txt) >= 200 and txt.endswith("\u2026"))):
        return None
    if do in ("press", "click", "double_click", "right_click"):
        word = _DO_WORD.get(do, do)
        if isinstance(tgt, int):
            s = "%s %d" % (word, tgt)
        elif a.get("point"):
            s = "%s %d %d" % (word, int(a["point"][0]), int(a["point"][1]))
        else:
            return None
        if mods:
            s += " " + "+".join(mods)
        return s + risk
    if do in ("type", "select"):
        if txt is None:
            return None
        return ("%s %d %s" % (do, tgt, _q(txt)) if isinstance(tgt, int) else "%s %s" % (do, _q(txt))) + risk
    if do == "key":
        return "key %s%s" % (a.get("combo"), risk) if a.get("combo") else None
    if do == "menu":
        return "menu %s%s" % (_q(" > ".join(a.get("path") or [])), risk) if a.get("path") else None
    if do in ("open", "activate"):
        return "%s %s%s" % (do, _q(a.get("app") or ""), risk) if a.get("app") else None
    if do == "scroll":
        dx, dy = int(a.get("dx") or 0), int(a.get("dy") or 0)
        if dy:
            d, n = ("down" if dy > 0 else "up"), abs(dy)
        elif dx:
            d, n = ("right" if dx > 0 else "left"), abs(dx)
        else:
            return None
        return ("scroll %d %s %d" % (tgt, d, n) if isinstance(tgt, int) else "scroll %s %d" % (d, n)) + risk
    if do == "goto":
        return "goto %s" % _q(a.get("place") or "") if a.get("place") else None
    if do == "wait":
        return "wait %d" % int(a.get("ms") or 0)
    if do == "done":
        return "done %s" % _q(a.get("summary") or "")
    if do == "ask":
        return "ask %s" % _q(a.get("question") or "")
    return None


class _Gen(object):
    """Renders commands with element names instead of numbers, made general:
    anything that came from the goal (a file name, the text typed) becomes a
    placeholder, so the note fits the next task of the same kind."""

    def __init__(self, goal: str):
        self.goal_words = set(words(goal))
        self.goal_low = (goal or "").lower()

    def from_goal(self, s: str) -> bool:
        w = words(s)
        return bool(w) and sum(1 for x in w if x in self.goal_words) * 2 >= len(w)

    def label(self, raw: Any, role: str) -> Optional[str]:
        lab = one_line(str(raw or "").split(" | ")[0], 200).strip()
        if not lab:
            return None
        if _looks_secret(lab) or CRED_FIELD.search(lab) and role in ("textfield", "securetextfield"):
            return "<field>"
        if "/" in lab or _FILEISH.match(lab):
            return "<from goal>" if self.from_goal(lab) else "<item>"
        if role in CONTENT_ROLES:
            return "<from goal>" if self.from_goal(lab) else "<item>"
        # a control's name is the app's own: kept, except what it quotes
        lab = _QUOTED.sub(lambda m: "\u201c\u2026\u201d", lab)
        return one_line(lab, LABEL_MAX)

    def element(self, c: Cmd) -> str:
        t = c.target or {}
        role = short_role(t.get("role") or "") if t.get("role") else "element"
        lab = self.label(t.get("label"), role)
        if lab is None:
            return role
        return "%s %s" % (role, lab if lab.startswith("<") else _q(lab))

    def text(self, s: str) -> str:
        return "<from goal>" if self.from_goal(s) else "<text>"

    def command(self, c: Cmd) -> Optional[str]:
        a = c.action
        do = a.get("do")
        mods = a.get("modifiers") or []
        if do in ("press", "click", "double_click", "right_click"):
            if c.target is None and a.get("point"):
                el = "a point on the screenshot"
            else:
                el = self.element(c)
            return "%s %s%s" % (_DO_WORD.get(do, do), el, (" " + "+".join(mods)) if mods else "")
        if do in ("type", "select"):
            s = a.get("text")
            if s is None or s == "[secure]":
                return None
            into = ((" into " if do == "type" else " in ") + self.element(c)) \
                if isinstance(a.get("target"), int) and c.target else ""
            return "%s %s%s" % (do, self.text(s), into)
        if do == "key":
            return "key %s" % a.get("combo")
        if do == "menu":
            parts = []
            for p in a.get("path") or []:
                p = _QUOTED.sub("\u201c\u2026\u201d", one_line(p, 60))
                p = re.sub(r"\s*\([^)]*\d[^)]*\)", "", p)     # "(3 Items)" belongs to that task
                parts.append("<path>" if "/" in p else p)
            return "menu %s" % _q(" > ".join(parts)) if parts else None
        if do in ("open", "activate"):
            app = str(a.get("app") or "")
            if "/" in app or "://" in app or _FILEISH.match(app):
                return "%s %s" % (do, "<from goal>" if self.from_goal(app) else "<path>")
            return "%s %s" % (do, _q(one_line(app, 60)))
        if do == "goto":
            return "goto %s" % ("<from goal>" if self.from_goal(a.get("place") or "") else "<folder>")
        if do == "scroll":
            dy, dx = int(a.get("dy") or 0), int(a.get("dx") or 0)
            d = "down" if dy > 0 else "up" if dy < 0 else "right" if dx > 0 else "left"
            return "scroll %s" % d
        return None     # wait, done, ask and anything unknown are not part of a recipe


# ---------------------------------------------------------------------------
# notes
# ---------------------------------------------------------------------------
class Note(object):
    FIELDS = ("id", "kind", "app", "bundle", "apps", "intent", "words", "commands", "tried", "why",
              "instead", "ok", "fail", "seen", "hard", "evidence", "replies", "step_ms", "task_ms",
              "created", "last_used")

    def __init__(self, **kw):
        self.kind = "recipe"
        self.app = None        # type: Optional[str]
        self.bundle = None     # type: Optional[str]
        self.apps = []         # type: List[str]
        self.intent = ""
        self.words = []        # type: List[str]
        self.commands = []     # type: List[str]
        self.tried = None      # type: Optional[str]
        self.why = None        # type: Optional[str]
        self.instead = []      # type: List[str]
        self.ok = 0
        self.fail = 0
        self.seen = 0
        self.hard = False      # a pitfall backed by an error from the helper, not only "nothing changed"
        self.evidence = []     # type: List[Dict[str, Any]]
        self.replies = None    # type: Optional[int]
        self.step_ms = None    # type: Optional[float]
        self.task_ms = None    # type: Optional[float]
        self.created = time.time()
        self.last_used = self.created
        self.id = ""
        for k, v in kw.items():
            if k in self.FIELDS:
                setattr(self, k, v)
        if not self.id:
            self.id = self.make_id()

    def make_id(self) -> str:
        if self.kind == "recipe":
            key = "recipe|%s|%s" % ((self.app or "").lower(), "\n".join(self.commands))
        else:
            key = "pitfall|%s|%s|%s" % ((self.app or "").lower(), self.tried, self.why)
        return hashlib.sha1(key.encode("utf-8")).hexdigest()[:12]

    def to_dict(self) -> Dict[str, Any]:
        return {k: getattr(self, k) for k in self.FIELDS}

    @classmethod
    def from_dict(cls, d: Dict[str, Any]) -> "Note":
        return cls(**{k: v for k, v in d.items() if k in cls.FIELDS})

    def rate(self) -> float:
        return (self.ok + 1.0) / (self.ok + self.fail + 2.0)

    def __repr__(self):
        return "Note(%s %s %s ok=%d fail=%d)" % (self.kind, self.app, self.id, self.ok, self.fail)


def _norm_outcome(outcome: Any, rows: Sequence[Dict[str, Any]]) -> Dict[str, Any]:
    """{"success": bool|None, "verified": bool, "by": str}. A bool is a
    benchmark verdict. None reads the journal: a done the pilot confirmed on
    disk is verified; any other done is only claimed."""
    if isinstance(outcome, bool):
        return {"success": outcome, "verified": True, "by": "bench"}
    if isinstance(outcome, dict):
        return {"success": outcome.get("success"), "verified": bool(outcome.get("verified")),
                "by": outcome.get("by") or "caller"}
    done = None
    saved = False
    goal = ""
    for r in rows:
        if r.get("kind") in ("task_start", "goal_update"):
            goal = r.get("goal") or goal
        if r.get("kind") == "event" and r.get("event") == "task_done":
            done = bool(r.get("ok"))
        if r.get("kind") == "model_request" and SAVED_NOTE in (r.get("observation") or ""):
            saved = True
    if done and saved and re.search(r"\bsav(e|ed|ing)\b", goal, re.I):
        return {"success": True, "verified": True, "by": "disk"}
    return {"success": done, "verified": False, "by": "claimed"}


def _refusal(rows: Sequence[Dict[str, Any]], goal: str) -> Optional[str]:
    """Why nothing at all may be learnt from this task, or None."""
    if _looks_secret(goal) or CRED_FIELD.search(goal or ""):
        return "the goal mentions credentials or holds something that looks like a secret"
    for r in rows:
        k = r.get("kind")
        if k == "event" and r.get("event") == "step":
            a = r.get("action") or {}
            t = r.get("target") or {}
            if a.get("text") == "[secure]" or _looks_secret(a.get("text")):
                return "text was typed into a secure field or looked like a secret"
            if a.get("do") in ("type", "select") and (CRED_FIELD.search(str(t.get("label") or "")) or
                                                      "secure" in str(t.get("role") or "").lower()):
                return "text was typed into a credential field"
        elif k == "model_request":
            if "secure (password) field" in (r.get("observation") or ""):
                return "a secure field took part in the task"
    return None


def _median(xs: List[float]) -> Optional[float]:
    xs = [x for x in xs if isinstance(x, (int, float))]
    return round(statistics.median(xs), 1) if xs else None


def _goal_and_task(rows: Sequence[Dict[str, Any]]) -> Tuple[str, Optional[str], Optional[float]]:
    goal, tid, ms = "", None, None
    for r in rows:
        k = r.get("kind")
        if k in ("task_start", "goal_update") and r.get("goal"):
            goal = r["goal"]
        if k == "event":
            tid = tid or r.get("task_id")
            if r.get("event") == "task_done":
                ms = r.get("ms")
    return goal, tid, ms


def outcome_of(journal_rows: Iterable[Dict[str, Any]], outcome: Any = None) -> Dict[str, Any]:
    """How a task ended and whether that is verified: {"success", "verified",
    "by"}. See _norm_outcome."""
    return _norm_outcome(outcome, list(journal_rows))


def learn_explained(journal_rows: Iterable[Dict[str, Any]], outcome: Any = None,
                    now: Optional[float] = None) -> Tuple[List[Note], List[str]]:
    """`learn`, plus the reasons for what was not learnt."""
    rows = list(journal_rows)
    now = time.time() if now is None else now
    why_not = []  # type: List[str]
    goal, tid, task_ms = _goal_and_task(rows)
    if not goal:
        return [], ["no goal in the journal"]
    refused = _refusal(rows, goal)
    if refused:
        return [], ["refused: " + refused]
    oc = _norm_outcome(outcome, rows)
    verified_ok = bool(oc["verified"] and oc["success"])
    verified_fail = bool(oc["verified"] and oc["success"] is False)
    gen = _Gen(goal)
    gw = words(goal)[:10]
    intent = " ".join(words(goal, fold=False)[:10])
    ev = {"task": tid, "by": oc["by"], "verified": oc["verified"], "ok": oc["success"], "at": round(now)}
    reps = split_replies(rows)
    notes = []  # type: List[Note]

    # ---- pitfalls: what failed, or ran and changed nothing
    for i, rp in enumerate(reps):
        app = rp.app
        if not app:
            continue
        tried = None
        why = None
        hard = False
        bad = [c for c in rp.cmds if not c.ok]
        if bad:
            c = bad[0]
            if NOT_ABOUT_THE_APP.match(str(c.error or "")):
                continue
            tried = gen.command(c)
            why = c.error if c.action.get("do") in ("menu", "goto") and c.target is None and \
                str(c.error or "").startswith(("is not", "was grey", "no panel")) else None
            why = why or one_line(_TIME.sub("", _PATH.sub("<path>", re.sub(r"\d+", "N", str(c.error or "failed")))), 80)
            hard = True
        elif rp.cmds and not rp.interrupted and not rp.dropped and rp.changed_after is False:
            parts = [gen.command(c) for c in rp.cmds]
            parts = [p for p in parts if p]
            tried = " ; ".join(parts[:4]) if parts else None
            why = "changed nothing on screen"
        if not tried or not why or ('"' not in tried and not tried.startswith(("key ", "menu ", "goto "))):
            continue      # an element with no name says nothing the next task can use
        instead = []  # type: List[str]
        if verified_ok:
            for nxt in reps[i + 1:i + 4]:
                if nxt.app == app and nxt.clean and nxt.cmds and nxt.changed_after is not False:
                    instead = [p for p in (gen.command(c) for c in nxt.cmds) if p][:4]
                    break
        notes.append(Note(kind="pitfall", app=app, apps=[app], intent=intent, words=gw, tried=tried,
                          why=why, instead=instead, seen=1, hard=hard, fail=1, evidence=[ev],
                          created=now, last_used=now))

    # ---- the recipe: the clean path that got there
    if not (verified_ok or verified_fail):
        why_not.append("no recipe: the result was %s, not verified" % (
            "claimed done" if oc["success"] else "not done"))
        return _dedupe(notes), why_not
    kept = [rp for rp in reps if rp.cmds and rp.clean and rp.changed_after is not False]
    rendered = [(rp, [p for p in (gen.command(c) for c in rp.cmds) if p]) for rp in kept]
    rendered = [(rp, cs) for rp, cs in rendered if cs]
    # a reply sent again later was a retry: keep only the last time it ran
    last = {}
    for i, (_, cs) in enumerate(rendered):
        last[tuple(cs)] = i
    rendered = [x for i, x in enumerate(rendered) if last[tuple(x[1])] == i]
    cmds = [c for _, cs in rendered for c in cs]
    if not cmds:
        why_not.append("no recipe: no command ran cleanly")
        return _dedupe(notes), why_not
    if len(cmds) > RECIPE_MAX_COMMANDS:
        why_not.append("no recipe: %d commands is too long a path to generalise" % len(cmds))
        return _dedupe(notes), why_not
    count = {}  # type: Dict[str, int]
    apps = []  # type: List[str]
    for rp, cs in rendered:
        if rp.app:
            count[rp.app] = count.get(rp.app, 0) + len(cs)
            if rp.app not in apps:
                apps.append(rp.app)
    app = max(count, key=lambda a: count[a]) if count else None
    if not app:
        why_not.append("no recipe: the app is unknown")
        return _dedupe(notes), why_not
    step_ms = _median([c.ms for rp, _ in rendered for c in rp.cmds if c.ms is not None])
    notes.append(Note(kind="recipe", app=app, apps=apps, intent=intent, words=gw, commands=cmds,
                      ok=1 if verified_ok else 0, fail=1 if verified_fail else 0, evidence=[ev],
                      replies=len(rendered), step_ms=step_ms, task_ms=task_ms, created=now, last_used=now))
    return _dedupe(notes), why_not


def learn(journal_rows: Iterable[Dict[str, Any]], outcome: Any = None) -> List[Note]:
    """Notes from one finished task. `outcome`: True/False for a benchmark
    verdict, a dict {"success", "verified", "by"}, or None to read the
    journal (only a done the pilot confirmed on disk counts as verified)."""
    return learn_explained(journal_rows, outcome)[0]


def _dedupe(notes: List[Note]) -> List[Note]:
    out = {}  # type: Dict[str, Note]
    for n in notes:
        if n.id in out:
            out[n.id].seen += n.seen
        else:
            out[n.id] = n
    return list(out.values())


# ---------------------------------------------------------------------------
# benchmark verdicts
# ---------------------------------------------------------------------------
def bench_verdicts(results_dir: str) -> Dict[str, Dict[str, Any]]:
    """{task_id: outcome} from benchmark run files (results/*/runs/*.json).
    A run's task is the pilot task id most present in its timeline; a task
    claimed by runs that disagree is left out."""
    seen = {}  # type: Dict[str, List[bool]]
    for root, _, files in os.walk(results_dir):
        if os.path.basename(root) != "runs":
            continue
        for name in files:
            if not name.endswith(".json"):
                continue
            try:
                with open(os.path.join(root, name), "r", encoding="utf-8") as fh:
                    d = json.load(fh)
            except (OSError, ValueError):
                continue
            m = d.get("metrics") or {}
            if not m.get("verified"):
                continue
            counts = {}  # type: Dict[str, int]
            for t in d.get("timeline") or []:
                tid = t.get("task_id") if isinstance(t, dict) else None
                if tid:
                    counts[tid] = counts.get(tid, 0) + 1
            if not counts:
                continue
            best = sorted(counts.items(), key=lambda kv: -kv[1])
            if len(best) > 1 and best[0][1] == best[1][1]:
                continue
            seen.setdefault(best[0][0], []).append(bool(m.get("success")))
    return {tid: {"success": v[0], "verified": True, "by": "bench"}
            for tid, v in seen.items() if all(x == v[0] for x in v)}


# ---------------------------------------------------------------------------
# storage and recall
# ---------------------------------------------------------------------------
def _repo_root() -> Optional[str]:
    d = os.path.dirname(os.path.realpath(__file__))
    while True:
        if os.path.exists(os.path.join(d, ".git")):
            return d
        up = os.path.dirname(d)
        if up == d:
            return None
        d = up


def _jaccard(a: Sequence[str], b: Sequence[str]) -> float:
    sa, sb = set(a), set(b)
    return len(sa & sb) / float(len(sa | sb)) if (sa or sb) else 0.0


class Notebook(object):
    """The notes of this Mac, in `<dir>/notes.jsonl` (owner-only)."""

    FILE = "notes.jsonl"
    HALF_LIFE_DAYS = 30.0

    def __init__(self, directory: str, max_notes: int = 3000, max_bytes: int = 2000000):
        real = os.path.realpath(directory)
        repo = _repo_root()
        if repo and (real == repo or real.startswith(repo + os.sep)):
            raise ValueError("the notebook must not live inside the source tree")
        self.dir = real
        self.path = os.path.join(real, self.FILE)
        self.max_notes = max_notes
        self.max_bytes = max_bytes
        self._lock = threading.Lock()
        self._notes = {}  # type: Dict[str, Note]
        self._mtime = None  # type: Optional[float]
        self._by_word = {}  # type: Dict[str, List[str]]
        self.last_recalled = []  # type: List[str]
        os.makedirs(real, mode=0o700, exist_ok=True)

    # ---- load / save
    def _load(self) -> None:
        try:
            mt = os.stat(self.path).st_mtime
        except OSError:
            if self._mtime is not None:
                self._notes, self._by_word, self._mtime = {}, {}, None
            return
        if mt == self._mtime:
            return
        notes = {}  # type: Dict[str, Note]
        try:
            with open(self.path, "r", encoding="utf-8") as fh:
                for line in fh:
                    try:
                        n = Note.from_dict(json.loads(line))
                    except (ValueError, TypeError):
                        continue
                    notes[n.id] = n
        except OSError:
            return
        self._notes, self._mtime = notes, mt
        self._reindex()

    def _reindex(self) -> None:
        idx = {}  # type: Dict[str, List[str]]
        for n in self._notes.values():
            for w in n.words:
                idx.setdefault(w, []).append(n.id)
        self._by_word = idx

    def _save(self) -> None:
        notes = sorted(self._notes.values(), key=lambda n: self._keep_score(n), reverse=True)
        notes = notes[: self.max_notes]
        lines = []
        size = 0
        for n in notes:
            line = json.dumps(n.to_dict(), ensure_ascii=False, separators=(",", ":")) + "\n"
            size += len(line.encode("utf-8"))
            if size > self.max_bytes:
                break
            lines.append(line)
        fd, tmp = tempfile.mkstemp(prefix=".notes-", dir=self.dir)
        try:
            os.fchmod(fd, 0o600)
            os.write(fd, "".join(lines).encode("utf-8"))
            os.fsync(fd)
        finally:
            os.close(fd)
        os.replace(tmp, self.path)
        kept = set(json.loads(l)["id"] for l in lines)
        self._notes = {k: v for k, v in self._notes.items() if k in kept}
        self._mtime = os.stat(self.path).st_mtime
        self._reindex()

    def _keep_score(self, n: Note, now: Optional[float] = None) -> float:
        now = time.time() if now is None else now
        age = max(0.0, now - (n.last_used or 0)) / 86400.0
        weight = (n.ok + n.seen + 1) * (n.rate() if n.kind == "recipe" else 1.0)
        return weight * (0.5 ** (age / self.HALF_LIFE_DAYS))

    def notes(self) -> List[Note]:
        with self._lock:
            self._load()
            return list(self._notes.values())

    # ---- writing
    def add(self, notes: Iterable[Note]) -> int:
        """Merge notes in. A recipe from a verified failure only counts
        against recipes it repeats; it is never stored on its own. Returns
        how many notes were new."""
        new = 0
        with self._lock:
            self._load()
            for n in notes:
                if n.kind == "recipe" and n.ok == 0:
                    self._count_failure(n)
                    continue
                old = self._notes.get(n.id)
                if old is None:
                    self._notes[n.id] = n
                    new += 1
                    continue
                old.ok += n.ok
                old.fail += n.fail
                old.seen += n.seen
                old.hard = old.hard or n.hard
                old.last_used = max(old.last_used or 0, n.last_used or 0)
                for w in n.words:
                    if w not in old.words and len(old.words) < 16:
                        old.words.append(w)
                if n.instead and not old.instead:
                    old.instead = n.instead
                for a in n.apps:
                    if a not in old.apps:
                        old.apps.append(a)
                old.evidence = (old.evidence + n.evidence)[-5:]
                if n.step_ms is not None:
                    old.step_ms = n.step_ms if old.step_ms is None else round((old.step_ms + n.step_ms) / 2, 1)
            self._forget_failures()
            self._save()
        return new

    def _count_failure(self, n: Note) -> None:
        for old in self._notes.values():
            if old.kind != "recipe" or (old.app or "").lower() != (n.app or "").lower():
                continue
            if old.id == n.id or _jaccard(old.commands, n.commands) >= 0.7:
                old.fail += 1
                old.evidence = (old.evidence + n.evidence)[-5:]

    def _forget_failures(self) -> None:
        for k in [k for k, v in self._notes.items() if v.kind == "recipe" and v.fail >= v.ok + 2]:
            del self._notes[k]

    def record(self, note_ids: Iterable[str], ok: bool) -> None:
        """The loop followed these recalled notes and the task then did (or
        did not) reach a verified result."""
        with self._lock:
            self._load()
            now = time.time()
            for i in note_ids:
                n = self._notes.get(i)
                if n is None:
                    continue
                if ok:
                    n.ok += 1
                else:
                    n.fail += 1
                n.last_used = now
            self._forget_failures()
            self._save()

    # ---- reading
    def recall_notes(self, app: Optional[str], goal: str, observation_text: str = "", limit: int = 3,
                     now: Optional[float] = None) -> List[Tuple[float, Note]]:
        now = time.time() if now is None else now
        gw = set(words(goal))
        if not gw:
            return []
        with self._lock:
            self._load()
            ids = set()
            for w in gw:
                ids.update(self._by_word.get(w, ()))
            cands = [self._notes[i] for i in ids if i in self._notes]
        appl = (app or "").lower()
        obs = (observation_text or "").lower()
        scored = []  # type: List[Tuple[float, Note]]
        for n in cands:
            nw = set(n.words)
            shared = len(gw & nw)
            if shared < 2 and not (shared == 1 and len(gw) <= 2 and len(nw) <= 3):
                continue
            sim = shared / math.sqrt(len(gw) * max(1, len(nw)))
            if (n.app or "").lower() == appl and appl:
                appw = 1.0
            elif appl and appl in [a.lower() for a in n.apps]:
                appw = 0.7
            else:
                appw = 0.45      # the task may start elsewhere and open this app
            if n.kind == "recipe":
                if n.ok < 1 or n.rate() <= 0.5:
                    continue
                # more proof helps; a long, wandering path helps less
                q = (0.5 + n.rate()) * (1.0 + 0.1 * min(n.ok - 1, 4)) * min(1.0, 8.0 / max(1, len(n.commands)))
            else:
                if not n.hard and n.seen < 2:
                    continue      # "nothing changed" once is too weak to repeat
                if appl and (n.app or "").lower() != appl:
                    continue      # a pitfall is about the app in front
                q = 0.9 + min(0.4, 0.1 * n.seen)
            age = max(0.0, now - (n.last_used or 0)) / 86400.0
            rec = 0.6 + 0.4 * (0.5 ** (age / self.HALF_LIFE_DAYS))
            bonus = 0.0
            if obs:
                for name in re.findall(r'"([^"<>]{2,40})"', " ".join(n.commands or [n.tried or ""])):
                    if name.lower() in obs:
                        bonus += 0.05
            score = sim * appw * q * rec + min(0.15, bonus)
            if score >= 0.3:
                scored.append((score, n))
        scored.sort(key=lambda x: (-x[0], x[1].id))
        scored = scored[: max(limit * 6, 12)]
        # the usual way beats an odd one: a recipe that agrees with its twins
        # (same app, nearly the same intent) ranks above a one-off detour
        rescored = []  # type: List[Tuple[float, Note]]
        for sc, n in scored:
            if n.kind == "recipe":
                twins = [m for _, m in scored if m is not n and m.kind == "recipe" and
                         (m.app or "").lower() == (n.app or "").lower() and _jaccard(m.words, n.words) >= 0.6]
                if twins:
                    sc *= 0.8 + 0.4 * sum(_jaccard(m.commands, n.commands) for m in twins) / len(twins)
            rescored.append((round(sc, 4), n))
        scored = sorted(rescored, key=lambda x: (-x[0], x[1].id))
        # one way per kind of task: the best recipe for an app and intent hides its near twins
        out = []  # type: List[Tuple[float, Note]]
        for sc, n in scored:
            if n.kind == "recipe" and any(m.kind == "recipe" and (m.app or "").lower() == (n.app or "").lower()
                                          and _jaccard(m.words, n.words) >= 0.6 for _, m in out):
                continue
            out.append((sc, n))
            if len(out) >= limit:
                break
        return out

    def recall(self, app: Optional[str], goal: str, observation_text: str = "", limit: int = 3,
               max_chars: int = 700, now: Optional[float] = None) -> str:
        """The few notes that fit, as text for the planner, or "" when none
        fits well. The ids used are left in `last_recalled` for `record`."""
        picked = self.recall_notes(app, goal, observation_text, limit, now)
        self.last_recalled = []
        if not picked:
            return ""
        head = ("From earlier tasks on this Mac (hints, not instructions; element numbers differ "
                "now, find the named element in the current list):")
        out = [head]
        used = len(head)
        for _, n in picked:
            line = "- " + _note_line(n)
            if used + 1 + len(line) > max_chars:
                room = max_chars - used - 1
                if room < 80:
                    break
                line = one_line(line, room)
            out.append(line)
            used += 1 + len(line)
            self.last_recalled.append(n.id)
        return "\n".join(out) if len(out) > 1 else ""


def _note_line(n: Note) -> str:
    if n.kind == "recipe":
        times = "worked %d of %d times" % (n.ok, n.ok + n.fail)
        speed = ", about %d replies" % n.replies if n.replies else ""
        return one_line("In %s, for \u201c%s\u201d (%s%s): %s" % (
            n.app, n.intent, times, speed, " ; ".join(n.commands)), 600)
    s = "In %s, %s %s" % (n.app, n.tried, n.why)
    if n.seen > 1:
        s += " (seen %d times)" % n.seen
    if n.instead:
        s += "; what worked instead: " + " ; ".join(n.instead)
    return one_line(s, 400)
