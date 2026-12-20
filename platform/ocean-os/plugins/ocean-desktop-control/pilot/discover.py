"""Find a command in any app by what it does.

A person who does not know an app searches for the command. This module does
the same over the app's menu bar, which the helper lists whole without opening
a menu (`menus {pid}`): it flattens the listing into commands, ranks them for
free text the way a command palette does, and says what an unfamiliar app can
do. Nothing here knows any particular app: the only word lists are verbs and
menu names common to every Mac app.

Pure apart from the optional on-disk cache, whose directory the caller passes.
Python 3.9 standard library only. DISCOVER.md documents the ranking."""

import difflib
import hashlib
import json
import os
import re
import tempfile
import time
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple, Union

from .risk import canon_combo

SCHEMA = 1

# ---------------------------------------------------------------- normalising

_FOLD = str.maketrans({
    "\u201c": '"', "\u201d": '"', "\u201e": '"', "\u00ab": '"', "\u00bb": '"',
    "\u2018": "'", "\u2019": "'", "\u201a": "'", "\u2026": " ", "\u00a0": " ",
    "\u2013": "-", "\u2014": "-", "\u2192": ">", "\u25b8": ">", "\u203a": ">",
})
_WORD = re.compile(r"[^\W_]+")
_PATH_SPLIT = re.compile(r"\s*>\s*")


def fold(text: str) -> str:
    """Case, curly quotes, ellipses, `&` and spacing folded away."""
    s = (text or "").translate(_FOLD).casefold()
    s = s.replace("...", " ").replace("&", " and ")
    return re.sub(r"\s+", " ", s).strip()


def words(text: str) -> List[str]:
    return _WORD.findall(fold(text))


def stem(w: str) -> str:
    """A light suffix stripper: exporting, exported, exports and export all
    give `export`; copies and copied give `copy`; saving and save give `sav`.
    Only ever compared with another stem."""
    if len(w) <= 3 or w.isdigit():
        return w
    if w.endswith("ies") and len(w) > 4:
        return w[:-3] + "y"
    if w.endswith("ied") and len(w) > 4:
        return w[:-3] + "y"
    for suf in ("ing", "ed"):
        if w.endswith(suf) and len(w) - len(suf) >= 3:
            b = w[:-len(suf)]
            if len(b) >= 4 and b[-1] == b[-2] and b[-1] not in "lsz":
                b = b[:-1]                  # stopping -> stop, but filling -> fill
            return b[:-1] if b.endswith("e") and len(b) > 3 else b
    if w.endswith("es") and len(w) > 4 and w[-3] in "sxz" or w.endswith(("ches", "shes")):
        return w[:-2]
    if w.endswith("s") and not w.endswith(("ss", "us", "is")) and len(w) > 3:
        w = w[:-1]
    if w.endswith("e") and len(w) > 3:
        w = w[:-1]
    return w


def _stems(ws: Iterable[str]) -> Tuple[str, ...]:
    return tuple(stem(w) for w in ws)


# ---------------------------------------------------------------- word lists
# Verbs and phrases that mean the same thing in any Mac app. Each group is a
# set of phrases; a query phrase from a group also finds the others, at a lower
# score than its own words. "close" and "quit" are deliberately in different
# groups: closing a window is not quitting the app.

SYNONYMS: Tuple[Tuple[str, ...], ...] = (
    ("save", "export", "save as"),
    ("close", "shut", "dismiss"),
    ("quit", "exit", "close app", "close the app", "kill", "terminate"),
    ("find", "search", "look up", "lookup", "locate", "look for"),
    ("settings", "preferences", "prefs", "options", "configure", "config", "setup"),
    ("zoom in", "bigger", "larger", "enlarge", "magnify", "increase size", "make bigger",
     "make text bigger", "text bigger", "bigger text", "larger text", "increase font size"),
    ("zoom out", "smaller", "shrink", "reduce size", "make smaller", "make text smaller",
     "text smaller", "smaller text", "decrease font size"),
    ("actual size", "reset zoom", "normal size", "default size"),
    ("new", "create", "make", "add"),
    ("delete", "remove", "erase", "trash", "discard", "clear"),
    ("duplicate", "copy", "clone"),
    ("open", "launch", "load"),
    ("show", "display", "reveal", "view", "unhide"),
    ("hide", "conceal"),
    ("rename", "change name"),
    ("full screen", "fullscreen", "maximize", "maximise"),
    ("minimize", "minimise"),
    ("reload", "refresh"),
    ("compress", "zip", "archive"),
    ("info", "information", "properties", "details", "inspector"),
    ("paste", "insert"),
    ("back", "previous", "prev"),
    ("forward", "next"),
    ("bookmark", "favorite", "favourite"),
    ("tag", "label"),
    ("rotate", "turn"),
    ("play", "resume"),
    ("pause", "stop"),
    ("mute", "silence"),
    ("share", "send"),
    ("color", "colour"),
    ("help", "manual", "documentation", "docs"),
    ("select all", "highlight all", "select everything"),
    ("go to", "jump to", "navigate to"),
    ("record", "capture"),
    ("print", "printout"),
)

# Words that carry no command meaning in a request. They never count against
# a command and only add a little when they match.
STOPWORDS = frozenset("""a an the my this that these those it its please i me you we can could
would want need how do does to of for with and or on onto into from current currently selected
some all every app application program""".split()) - {"all"}
# Verbs a person puts in front of the thing they want ("open settings", "go
# to downloads", "use dark mode"). They count when they match and never count
# against a command that lacks them.
WEAK = frozenset("""open go use click press choose pick run do activate launch turn toggle get
make set put switch start hit tap""".split())
# Titles that read like content (a page title, a profile name, an address),
# not a command.
_CONTENT_TITLE = re.compile(r"\s[-|\u2013\u2014]\s|://|\.(?:com|org|net|io|app)\b|^~?/")

# Menus and submenus that list content (recent files, windows, history), not
# commands. Generic to macOS.
CONTENT_MENUS = frozenset(["recent items", "open recent", "services", "recent", "recently closed",
                           "recently viewed"])
# Commands every Mac app has. describe_app leaves them out: they tell a planner
# nothing about what this app is for. search still finds them.
COMMON_TITLES = frozenset(fold(t) for t in """about|settings|preferences|services|hide others|
show all|quit|undo|redo|cut|copy|paste|paste and match style|delete|select all|deselect all|find|
find next|find previous|use selection for find|jump to selection|find and replace|spelling and grammar|
substitutions|transformations|speech|start dictation|emoji and symbols|autofill|writing tools|close|
close window|close all|close tab|save|save as|duplicate|rename|move to|revert to|print|page setup|
minimize|minimize all|zoom|zoom all|fill|center|move and resize|full screen tile|bring all to front|
enter full screen|exit full screen|show tab bar|hide tab bar|show all tabs|show toolbar|hide toolbar|
customize toolbar|show sidebar|hide sidebar|remove window from set|merge all windows|
move tab to new window|show next tab|show previous tab|arrange in front|search|help|new window|
new tab|open|open recent|show clipboard|share|export as pdf|import|actual size|zoom in|zoom out|
spelling|font|text|writing direction|layout orientation""".replace(
    "\n", "").split("|"))
_COMMON_PREFIX = ("about ", "hide ", "quit ", "log out", "force quit", "undo ", "redo ")
# In the Window menu, what follows these is the list of open windows.
_WINDOW_LIST_AFTER = frozenset(["bring all to front", "arrange in front"])
_SKIP_DESCRIBE = frozenset(["apple", "help", "window"])

_SYN_INDEX: Dict[Tuple[str, ...], List[Tuple[str, ...]]] = {}


def _build_syn_index() -> None:
    for group in SYNONYMS:
        phrases = [_stems(words(p)) for p in group]
        for p in phrases:
            alts = _SYN_INDEX.setdefault(p, [])
            for q in phrases:
                if q != p and q not in alts:
                    alts.append(q)


_build_syn_index()
_SYN_MAXLEN = max(len(k) for k in _SYN_INDEX)

# ---------------------------------------------------------------- shortcuts

_MOD_SHOW = ("cmd", "ctrl", "alt", "shift")


def norm_shortcut(raw: Optional[str]) -> Optional[str]:
    """The helper's combo in the pilot's key syntax, modifiers in the order
    cmd, ctrl, alt, shift. None when absent, or when there is no modifier and
    the key is a single character: the helper reports the globe-key shortcut
    of Enter Full Screen as a bare `f`, and pressing a bare letter would type
    it."""
    if not raw:
        return None
    s = raw.strip().lower()
    if s.endswith("++"):
        parts, key = s[:-2].split("+"), "+"
    else:
        parts = s.split("+")
        key = parts.pop() if parts else ""
    mods = [m for m in parts if m and m != "fn"]
    if not key:
        return None
    if not mods and len(key) == 1:
        return None
    mods = sorted(set(mods), key=lambda m: _MOD_SHOW.index(m) if m in _MOD_SHOW else 9)
    return "+".join(mods + [key])


# ---------------------------------------------------------------- the index

class Command(object):
    __slots__ = ("path", "enabled", "shortcut", "raw_shortcut", "also", "mark", "content", "order",
                 "copies", "title_words", "title_stems", "title_set", "parent_set", "title_fold",
                 "path_fold", "combo", "stale")

    def __init__(self, path: Sequence[str], enabled: bool, shortcut: Optional[str] = None,
                 raw_shortcut: Optional[str] = None, also: Sequence[str] = (), mark: Optional[str] = None,
                 content: bool = False, order: int = 0, copies: int = 1):
        self.path = tuple(path)
        self.enabled = bool(enabled)
        self.shortcut = shortcut
        self.raw_shortcut = raw_shortcut
        self.also = list(also)
        self.mark = mark
        self.content = bool(content)
        self.order = order
        self.copies = copies
        self.stale = False
        self._derive()

    def _derive(self) -> None:
        self.title_words = tuple(words(self.path[-1]))
        self.title_stems = _stems(self.title_words)
        self.title_set = frozenset(self.title_stems) | frozenset(self.title_words)
        pw = [w for part in self.path[:-1] for w in words(part)]
        self.parent_set = frozenset(_stems(pw)) | frozenset(pw)
        self.title_fold = " ".join(self.title_words)
        self.path_fold = " ".join(" ".join(words(p)) for p in self.path)
        self.combo = canon_combo(self.shortcut) if self.shortcut else ""

    @property
    def title(self) -> str:
        return self.path[-1]

    @property
    def menu(self) -> str:
        """The path as the planner's `menu "..."` command takes it."""
        return " > ".join(self.path)

    def to_json(self) -> Dict[str, Any]:
        d: Dict[str, Any] = {"p": list(self.path), "e": self.enabled}
        for k, v in (("s", self.shortcut), ("r", self.raw_shortcut), ("m", self.mark)):
            if v:
                d[k] = v
        if self.also:
            d["a"] = self.also
        if self.content:
            d["c"] = 1
        if self.copies > 1:
            d["n"] = self.copies
        return d

    @classmethod
    def from_json(cls, d: Dict[str, Any], order: int) -> "Command":
        return cls(d["p"], d.get("e", True), d.get("s"), d.get("r"), d.get("a") or (), d.get("m"),
                   bool(d.get("c")), order, int(d.get("n") or 1))


class Index(object):
    """Every command of one app's menu bar."""

    def __init__(self, commands: List[Command], tops: List[Tuple[str, int]], truncated: bool = False,
                 app: Optional[Dict[str, Any]] = None, stats: Optional[Dict[str, int]] = None,
                 built_at: Optional[float] = None, cached: bool = False):
        self.commands = commands
        self.tops = tops
        self.truncated = bool(truncated)
        self.app = dict(app or {})
        self.stats = dict(stats or {})
        self.built_at = built_at if built_at is not None else time.time()
        self.cached = cached
        self._by_combo: Optional[Dict[str, List[Command]]] = None

    def __len__(self) -> int:
        return len(self.commands)

    def top_titles(self) -> List[str]:
        return [t for t, _ in self.tops]

    def by_combo(self, combo: str) -> List[Command]:
        if self._by_combo is None:
            m: Dict[str, List[Command]] = {}
            for c in self.commands:
                for s in ([c.shortcut] if c.shortcut else []) + c.also:
                    m.setdefault(canon_combo(s), []).append(c)
            self._by_combo = m
        return list(self._by_combo.get(canon_combo(combo or ""), []))

    def to_json(self) -> Dict[str, Any]:
        return {"schema": SCHEMA, "app": self.app, "tops": [list(t) for t in self.tops],
                "truncated": self.truncated, "stats": self.stats, "built_at": self.built_at,
                "commands": [c.to_json() for c in self.commands]}

    @classmethod
    def from_json(cls, d: Dict[str, Any]) -> "Index":
        if d.get("schema") != SCHEMA:
            raise ValueError("schema")
        cmds = [Command.from_json(c, i) for i, c in enumerate(d.get("commands") or [])]
        for c in cmds:
            c.stale = True              # enabled flags are as of when it was read
        return cls(cmds, [(t[0], int(t[1])) for t in d.get("tops") or []], bool(d.get("truncated")),
                   d.get("app") or {}, d.get("stats") or {}, d.get("built_at"), cached=True)


def _is_dict(x: Any) -> bool:
    return isinstance(x, dict)


def _flatten_level(items: List[Dict[str, Any]], prefix: List[str], content: bool, out: List[Command],
                   seen: Dict[Tuple[str, ...], Command], stats: Dict[str, int], depth: int) -> None:
    items = [x for x in (items or []) if _is_dict(x)]
    # Section headers: disabled, no shortcut, no submenu, and the same title
    # more than once in one list (a window-tiling menu repeats "Quarters").
    counts: Dict[str, int] = {}
    for x in items:
        if not x.get("enabled", True) and not x.get("shortcut") and not x.get("submenu") \
                and not x.get("alternate"):
            k = fold(x.get("title") or "")
            counts[k] = counts.get(k, 0) + 1
    last_primary: Dict[str, Command] = {}
    for x in items:
        title = (x.get("title") or "").strip()
        if not title or set(title) <= set("-\u2014\u2013 "):
            stats["separators"] = stats.get("separators", 0) + 1
            continue
        if counts.get(fold(title), 0) > 1 and not x.get("enabled", True) and not x.get("shortcut") \
                and not x.get("submenu"):
            stats["headers"] = stats.get("headers", 0) + 1
            continue
        sub = x.get("submenu")
        if isinstance(sub, list) and sub and depth < 3:
            _flatten_level(sub, prefix + [title], content or fold(title) in CONTENT_MENUS, out, seen,
                           stats, depth + 1)
            continue
        raw = x.get("shortcut")
        sc = norm_shortcut(raw)
        if raw and not sc:
            stats["bare_shortcuts"] = stats.get("bare_shortcuts", 0) + 1
        if x.get("alternate"):
            stats["alternates"] = stats.get("alternates", 0) + 1
            prim = last_primary.get(fold(title))
            if prim is not None:
                if sc and sc != prim.shortcut and sc not in prim.also:
                    prim.also.append(sc)
                continue
        path = tuple(prefix + [title])
        key = tuple(fold(p) for p in path)
        prev = seen.get(key)
        if prev is not None:            # the same title twice under one menu
            stats["duplicates"] = stats.get("duplicates", 0) + 1
            prev.copies += 1
            if not prev.enabled and x.get("enabled", True):
                prev.enabled = True
            if sc and not prev.shortcut:
                prev.shortcut, prev.raw_shortcut = sc, raw
                prev.combo = canon_combo(sc)
            elif sc and sc != prev.shortcut and sc not in prev.also:
                prev.also.append(sc)
            last_primary[fold(title)] = prev
            continue
        c = Command(path, x.get("enabled", True), sc, raw if raw != sc else None, (), x.get("mark"),
                    content, len(out))
        seen[key] = c
        last_primary[fold(title)] = c
        out.append(c)


def build_index(menus_result: Union[Dict[str, Any], List[Dict[str, Any]]],
                app: Optional[Dict[str, Any]] = None) -> Index:
    """Flatten the helper's `menus` result (or its `menus` list) into commands
    with full paths, enabled flags and normalised shortcuts. Separators and
    section headers are skipped; option-key alternates are folded into their
    primary item's `also` shortcuts; the same title twice under one menu is
    one command."""
    if isinstance(menus_result, dict):
        menus = menus_result.get("menus") or []
        truncated = bool(menus_result.get("truncated"))
    else:
        menus, truncated = menus_result or [], False
    out: List[Command] = []
    seen: Dict[Tuple[str, ...], Command] = {}
    stats: Dict[str, int] = {}
    tops: List[Tuple[str, int]] = []
    for m in menus:
        if not _is_dict(m):
            continue
        t = (m.get("title") or "").strip()
        before = len(out)
        _flatten_level(m.get("items") or [], [t], fold(t) in CONTENT_MENUS, out, seen, stats, 2)
        if fold(t) == "window":
            mine = out[before:]
            last = max([i for i, c in enumerate(mine) if len(c.path) == 2
                        and c.title_fold in _WINDOW_LIST_AFTER] or [-1])
            if last >= 0:
                for c in mine[last + 1:]:
                    if len(c.path) == 2 and not c.shortcut:
                        c.content = True
        tops.append((t, len(out) - before))
    stats["commands"] = len(out)
    return Index(out, tops, truncated, app, stats)


# ---------------------------------------------------------------- searching

class Hit(object):
    __slots__ = ("command", "score", "why")

    def __init__(self, command: Command, score: float, why: str):
        self.command, self.score, self.why = command, score, why

    path = property(lambda self: self.command.path)
    title = property(lambda self: self.command.title)
    menu = property(lambda self: self.command.menu)
    enabled = property(lambda self: self.command.enabled)
    shortcut = property(lambda self: self.command.shortcut)

    def __repr__(self) -> str:
        return "Hit(%r, %.1f, %s)" % (self.menu, self.score, self.why)


class _Unit(object):
    __slots__ = ("words", "stems", "alts", "stop", "weak")

    def __init__(self, ws: Sequence[str], alts: List[Tuple[str, ...]], stop: bool, weak: bool = False):
        self.words = tuple(ws)
        self.stems = _stems(ws)
        self.alts = alts
        self.stop = stop
        self.weak = weak


def _units(ws: List[str]) -> List[_Unit]:
    """The query as units: a phrase from the synonym table (`zoom in`,
    `select all`) is one unit, every other word is its own."""
    st = list(_stems(ws))
    out: List[_Unit] = []
    i = 0
    while i < len(ws):
        took = False
        for n in range(min(_SYN_MAXLEN, len(ws) - i), 1, -1):
            key = tuple(st[i:i + n])
            if key in _SYN_INDEX:
                weak = all(w in WEAK or w in STOPWORDS for w in ws[i:i + n])
                out.append(_Unit(ws[i:i + n], _SYN_INDEX[key], False, weak))
                i += n
                took = True
                break
        if took:
            continue
        w = ws[i]
        out.append(_Unit([w], _SYN_INDEX.get((st[i],), []), w in STOPWORDS, w in WEAK))
        i += 1
    if out and all(u.stop or u.weak for u in out):
        for u in out:
            u.stop = u.weak = False
    return out


def _has_all(stems: Tuple[str, ...], s: frozenset) -> bool:
    return all(x in s for x in stems)


def _close(w: str, pool: frozenset) -> bool:
    """A typo: one word within a small edit of a title word."""
    if len(w) < 5:
        return False
    for t in pool:
        if abs(len(t) - len(w)) <= 2 and t[:1] == w[:1] and len(t) >= 4 \
                and difflib.SequenceMatcher(None, w, t).ratio() >= 0.84:
            return True
    return False


def _unit_score(u: _Unit, c: Command) -> Tuple[float, bool]:
    """(how well the unit matches, whether in the title itself)."""
    if _has_all(u.stems, c.title_set) or _has_all(u.words, c.title_set):
        return 1.0, True
    if len(u.words) == 1 and len(u.words[0]) >= 3:
        w = u.words[0]
        for t in c.title_words:
            if t.startswith(w) or (len(t) >= 4 and w.startswith(t) and len(w) - len(t) <= 3):
                return 0.75, True
    for a in u.alts:
        if _has_all(a, c.title_set):
            return 0.6, True
    if _has_all(u.stems, c.parent_set) or _has_all(u.words, c.parent_set):
        return 0.55, False
    for a in u.alts:
        if _has_all(a, c.parent_set):
            return 0.35, False
    if len(u.words) == 1 and _close(u.words[0], frozenset(c.title_words)):
        return 0.5, True
    return 0.0, False


def search(index: Index, query: str, limit: int = 8, min_score: float = 30.0) -> List[Hit]:
    """Commands for a free-text query, best first. `query` may be words ("make
    text bigger"), a title ("Export as PDF…") or a path ("File > Export").
    Greyed-out commands rank lower but are returned and marked."""
    if not query or not index.commands:
        return []
    parts = [p for p in _PATH_SPLIT.split(fold(query)) if p.strip()]
    if not parts:
        return []
    want_title = " ".join(words(parts[-1]))
    want_path = [" ".join(words(p)) for p in parts[:-1]]
    ws = words(" ".join(parts))
    if not ws:
        return []
    units = _units(ws)
    req = [u for u in units if not u.stop and not u.weak]
    weak = [u for u in units if u.weak]
    opt = [u for u in units if u.stop]
    need = 1 if len(req) <= 2 else (len(req) + 1) // 2
    qset = set()
    for u in units:
        qset.update(u.stems)
        qset.update(u.words)
        for a in u.alts:
            qset.update(a)
    hits: List[Hit] = []
    for c in index.commands:
        total, got, in_title = 0.0, 0, 0
        for u in req:
            s, t = _unit_score(u, c)
            if s > 0:
                got += 1
                total += s
                in_title += t
        cov = total / len(req) if req else 0.0
        if got < need and c.title_fold != want_title:
            # Only the verb matched ("open a file" and the item is "Open…").
            if not any(_has_all(u.stems, c.title_set) for u in weak):
                continue
            cov = 0.4
        score = 100.0 * cov
        why = "words"
        if c.title_fold == want_title:
            score += 40
            why = "title"
        elif want_title and c.title_fold.startswith(want_title + " "):
            score += 15
            why = "prefix"
        elif want_title and (" " + want_title + " ") in (" " + c.title_fold + " "):
            score += 10
            why = "phrase"
        if want_path:
            pf = [" ".join(words(p)) for p in c.path[:-1]]
            if all(any(w == p or p.startswith(w) for p in pf) for w in want_path):
                score += 15
        if req and in_title == len(req) and got == len(req):
            score += 10
        for u in weak:
            if _unit_score(u, c)[1]:
                score += 8
        for u in opt:
            if _has_all(u.stems, c.title_set):
                score += 2
        if c.title_stems:
            score += 20.0 * sum(1 for t in c.title_stems if t in qset) / len(c.title_stems)
        if not c.enabled:
            score -= 12
        if c.content:
            score -= 25
        elif _CONTENT_TITLE.search(c.title):
            score -= 12
        if c.path and fold(c.path[0]) == "apple":
            score -= 6
        if c.shortcut:
            score += 1.5
        if len(c.path) > 2:
            score -= 2
        if c.mark:
            score += 0.5
        if score >= min_score:
            hits.append(Hit(c, score, why))
    hits.sort(key=lambda h: (-h.score, h.command.order))
    return hits[:max(0, limit)]


def render_hits(hits: Sequence[Hit], max_chars: int = 900) -> str:
    """One line per hit for the planner:
    `File > Export To > PDF…  (cmd+shift+e)`, `Edit > Find…  [greyed out now]`."""
    if not hits:
        return "No menu command matches."
    lines = []
    used = 0
    for h in hits:
        c = h.command
        s = c.menu
        if c.shortcut:
            s += "  (%s)" % c.shortcut
        if c.mark:
            s += "  [checked]"
        if not c.enabled:
            s += "  [greyed out when last read]" if c.stale else "  [greyed out now]"
        if used + len(s) + 1 > max_chars and lines:
            break
        lines.append(s)
        used += len(s) + 1
    return "\n".join(lines)


def shortcuts_for(index: Index, query: Union[str, Sequence[str]], limit: int = 5) -> List[Hit]:
    """The best matching commands that have a keyboard shortcut."""
    q = query if isinstance(query, str) else " ".join(query)
    return [h for h in search(index, q, limit=max(limit * 4, 12)) if h.command.shortcut][:limit]


def command_for_shortcut(index: Index, combo: str) -> List[Command]:
    """What a key combination does in this app, from its menus."""
    return index.by_combo(combo)


def _is_common(c: Command) -> bool:
    t = c.title_fold
    if t in COMMON_TITLES:
        return True
    return any(t.startswith(p) for p in _COMMON_PREFIX)


def describe_app(index: Index, max_chars: int = 600) -> str:
    """What this app can do, for a planner that has never seen it: its menus
    and its most distinctive commands (not the ones every Mac app has), with
    their shortcuts, within `max_chars`."""
    name = (index.app or {}).get("name") or (index.tops[1][0] if len(index.tops) > 1 else "This app")
    menus = [t for t, n in index.tops if fold(t) not in ("apple", "help") and n]
    usable = sum(1 for c in index.commands if not c.content and fold(c.path[0]) != "apple")
    head = "%s: %d menu commands in %s." % (name, usable, ", ".join(menus) or "no menus")
    if index.truncated:
        head += " (The listing was cut short; some commands are missing.)"
    per: Dict[str, List[Command]] = {}
    for c in index.commands:
        top = fold(c.path[0])
        if top in _SKIP_DESCRIBE or c.content or _is_common(c) \
                or any(fold(p) in COMMON_TITLES for p in c.path[1:-1]):
            continue
        per.setdefault(c.path[0], []).append(c)
    for k in per:
        per[k].sort(key=lambda c: (-(2 * bool(c.shortcut) + c.enabled + (len(c.path) == 2)), c.order))
    order = [t for t, _ in index.tops if t in per]
    # The app menu (second menu) is mostly About/Settings/Quit: put it last.
    if len(index.tops) > 1 and index.tops[1][0] in order:
        order.remove(index.tops[1][0])
        order.append(index.tops[1][0])
    chosen: Dict[str, List[str]] = {t: [] for t in order}
    budget = max_chars - len(head) - len(" Notable: ")
    used = 0
    rnd = 0
    progressed = True
    while progressed and budget > 0:
        progressed = False
        for t in order:
            if rnd >= len(per[t]):
                continue
            c = per[t][rnd]
            label = " > ".join(c.path[1:]) + (" (%s)" % c.shortcut if c.shortcut else "")
            cost = len(label) + 2 + (len(t) + 4 if not chosen[t] else 0)
            if used + cost > budget:
                continue
            chosen[t].append(label)
            used += cost
            progressed = True
        rnd += 1
    body = "; ".join("%s: %s" % (t, ", ".join(v)) for t, v in chosen.items() if v)
    out = head + (" Notable: " + body + "." if body else "")
    return out[:max_chars]


# ---------------------------------------------------------------- cache

_PKG_ROOT = os.path.realpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))


def cache_key(app: Optional[Dict[str, Any]], top_titles: Sequence[str]) -> str:
    """Bundle id (else name), app version and the top-level menu titles. The
    titles can be read cheaply (`menus {titles_only: true}`) before deciding
    whether a full walk is needed."""
    app = app or {}
    ident = app.get("bundle_id") or app.get("name") or ""
    raw = json.dumps([ident, str(app.get("version") or ""), [str(t) for t in top_titles]],
                     ensure_ascii=False)
    return hashlib.sha256(raw.encode("utf-8")).hexdigest()[:32]


def _check_dir(cache_dir: str) -> str:
    d = os.path.realpath(os.path.expanduser(cache_dir))
    if d == _PKG_ROOT or d.startswith(_PKG_ROOT + os.sep):
        raise ValueError("the discover cache must live outside the source tree")
    return d


def load_cached(cache_dir: str, key: str, max_age_s: float = 7 * 86400) -> Optional[Index]:
    """The cached index for `key`, or None (missing, too old, unreadable)."""
    try:
        d = _check_dir(cache_dir)
        p = os.path.join(d, key + ".json")
        st = os.stat(p)
        if max_age_s and time.time() - st.st_mtime > max_age_s:
            return None
        with open(p, "r", encoding="utf-8") as f:
            ix = Index.from_json(json.load(f))
        os.utime(p, None)               # recently used stays longest
        return ix
    except (OSError, ValueError, KeyError, TypeError):
        return None


def store_cached(cache_dir: str, key: str, index: Index, max_files: int = 128,
                 max_bytes: int = 16 * 1024 * 1024) -> bool:
    """Write `index` under `key`, then evict the least recently used files
    beyond `max_files` or `max_bytes`. A truncated listing is never cached."""
    if index.truncated:
        return False
    d = _check_dir(cache_dir)
    os.makedirs(d, mode=0o700, exist_ok=True)
    data = json.dumps(index.to_json(), ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    fd, tmp = tempfile.mkstemp(prefix=".tmp-", dir=d)
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(data)
        os.chmod(tmp, 0o600)
        os.replace(tmp, os.path.join(d, key + ".json"))
    except OSError:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        return False
    _evict(d, max_files, max_bytes)
    return True


def _evict(d: str, max_files: int, max_bytes: int) -> None:
    try:
        ents = []
        for n in os.listdir(d):
            if n.endswith(".json") and not n.startswith("."):
                p = os.path.join(d, n)
                st = os.stat(p)
                ents.append((st.st_mtime, st.st_size, p))
    except OSError:
        return
    ents.sort(reverse=True)
    total = 0
    for i, (_, size, p) in enumerate(ents):
        total += size
        if i >= max_files or total > max_bytes:
            try:
                os.unlink(p)
            except OSError:
                pass


def get_index(menus_result: Dict[str, Any], app: Optional[Dict[str, Any]] = None,
              cache_dir: Optional[str] = None) -> Index:
    """build_index plus the cache: the index for this app's listing, stored
    for the next look-up when `cache_dir` is given."""
    ix = build_index(menus_result, app)
    if cache_dir:
        store_cached(cache_dir, cache_key(app, ix.top_titles()), ix)
    return ix


def cached_index(cache_dir: str, app: Optional[Dict[str, Any]], top_titles: Sequence[str],
                 max_age_s: float = 7 * 86400) -> Optional[Index]:
    """The index stored for this app and these top-level menus, if any. Its
    enabled flags are as of when it was read: render_hits says so."""
    return load_cached(cache_dir, cache_key(app, top_titles), max_age_s)
