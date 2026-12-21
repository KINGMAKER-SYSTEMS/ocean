"""Where a folder the person named is.

The planner is good at saying which folder ("the bench folder") and bad at
copying an eighty-character path, so it never has to: `goto "bench"` is
resolved here to a real path and the pilot types it. The lookup uses, in
order, a path the person or planner gave outright, the places seen in this
task (window locations), the items on screen, and then the disk itself: a
bounded walk of the home folder by name, newest first. Spotlight is not used;
it is often off.
"""
import os
import re
import time
from collections import deque
from typing import Dict, Iterable, List, Optional, Tuple

from .observe import Observation

# Folders a walk never enters: large, generated or private trees.
SKIP_DIRS = frozenset([
    "Library", "Applications", "node_modules", "target", "build", "dist", "venv", "__pycache__", "Pods",
    "DerivedData", "Photos Library.photoslibrary", "Music", "Movies", "Pictures"])
FILE_PANEL_BUTTONS = re.compile(r"^\s*(save|open|choose|export|select|move|import|upload|attach|insert)\s*$", re.I)
PANEL_FIELD_ROLES = frozenset(["AXTextField", "AXComboBox", "AXOutline", "AXBrowser"])


def _key(name: str) -> str:
    s = re.sub(r"\s+", " ", (name or "").strip().strip("\"'")).lower()
    s = re.sub(r"^(the|my)\s+", "", s)
    return re.sub(r"\s+(folder|directory)$", "", s)


def file_panel(ob: Optional[Observation]) -> bool:
    """A Save or Open panel is in front: a Cancel button, a Save / Open /
    Choose button, and a name field or a file list. An alert that only asks
    Save or Cancel has no field and is not one."""
    if ob is None:
        return False
    cancel = commit = field = False
    for c in ob.candidates:
        lab = (c.label or "").strip()
        if c.role == "AXButton":
            if lab.lower() == "cancel":
                cancel = True
            elif FILE_PANEL_BUTTONS.match(lab):
                commit = True
        elif c.role in PANEL_FIELD_ROLES:
            field = True
    return cancel and commit and field


def _subdirs(d: str) -> List[Tuple[float, str, str]]:
    """(mtime, name, path) of the folders in `d` a walk may enter or match."""
    out = []  # type: List[Tuple[float, str, str]]
    try:
        with os.scandir(d) as it:
            for e in it:
                if e.name.startswith(".") or not e.is_dir(follow_symlinks=False):
                    continue
                try:
                    mtime = e.stat(follow_symlinks=False).st_mtime
                except OSError:
                    mtime = 0.0
                out.append((mtime, e.name, e.path))
    except OSError:
        pass
    return out


def _enterable(name: str) -> bool:
    return name not in SKIP_DIRS and not name.endswith((".app", ".photoslibrary", ".xcodeproj"))


def recent_trail(want: str, roots: List[str], budget_ms: float, max_depth: int = 8) -> List[Tuple[float, str]]:
    """Folders called `want` reached by always entering the most recently
    changed folder next, whatever its depth. A folder made a moment ago,
    however deep, is found in a few milliseconds: making it touched every
    folder on the way down to it."""
    import heapq
    t_end = time.monotonic() + budget_ms / 1000.0
    heap = [(0.0, r, 0) for r in roots]
    hits = []  # type: List[Tuple[float, str]]
    while heap and time.monotonic() < t_end and not hits:
        _, d, depth = heapq.heappop(heap)
        for mtime, name, path in _subdirs(d):
            if name.lower() == want:
                hits.append((mtime, path))
            if depth + 1 < max_depth and _enterable(name):
                heapq.heappush(heap, (-mtime, path, depth + 1))
    return hits


def find_folder(name: str, roots: Optional[Iterable[str]] = None, budget_ms: float = 600.0,
                max_depth: int = 6, limit: int = 8) -> List[str]:
    """Folders called `name` (case ignored) under the home folder, newest
    first: a walk level by level, most recently changed folders first within
    a level, that stops at the first level that has the name or when
    `budget_ms` runs out."""
    want = _key(name)
    if not want or "/" in want:
        return []
    level = [r for r in (roots if roots is not None else [os.path.expanduser("~")]) if os.path.isdir(r)]
    t_end = time.monotonic() + budget_ms / 1000.0
    hits = []  # type: List[Tuple[float, str]]
    for depth in range(max_depth):
        nxt = []  # type: List[Tuple[float, str]]
        found = False
        for d in level:
            if time.monotonic() >= t_end:
                break
            for mtime, sub, path in _subdirs(d):
                if sub.lower() == want:
                    found = True
                    if (mtime, path) not in hits:
                        hits.append((mtime, path))
                if _enterable(sub):
                    nxt.append((mtime, path))
        if found or time.monotonic() >= t_end:
            break
        nxt.sort(reverse=True)
        level = [p for _, p in nxt]
    hits.sort(reverse=True)
    return [p for _, p in hits[:limit]]


class PlaceIndex(object):
    """Every folder name under the home folder, read once in the background
    and again every few minutes, so a folder this Mac's owner names is found
    without a walk. Held in memory only; nothing of it leaves the process
    but the one path a goto resolves to."""

    def __init__(self, roots: Optional[Iterable[str]] = None, max_depth: int = 6, max_dirs: int = 120000):
        self.roots = [r for r in (roots if roots is not None else [os.path.expanduser("~")]) if os.path.isdir(r)]
        self.max_depth = max_depth
        self.max_dirs = max_dirs
        self.names = {}        # type: Dict[str, List[Tuple[int, str]]]  lowered name -> [(depth, path)]
        self.built = 0.0       # monotonic time of the last full read; 0 until the first
        self.count = 0
        self.ms = 0.0

    def build(self, should_stop=None) -> None:
        t0 = time.monotonic()
        names = {}  # type: Dict[str, List[Tuple[int, str]]]
        level, n = list(self.roots), 0
        for depth in range(self.max_depth):
            nxt = []
            for d in level:
                if n >= self.max_dirs or (should_stop is not None and should_stop()):
                    break
                for _, sub, path in _subdirs(d):
                    n += 1
                    names.setdefault(sub.lower(), []).append((depth + 1, path))
                    if _enterable(sub):
                        nxt.append(path)
            level = nxt
        self.names, self.count = names, n
        self.ms = (time.monotonic() - t0) * 1000
        self.built = time.monotonic()

    def lookup(self, name: str, limit: int = 8) -> List[str]:
        """Folders of that name still on disk: shallowest level first, newest first within it."""
        got = []
        for depth, path in self.names.get(_key(name), ()):
            try:
                got.append((depth, -os.stat(path).st_mtime, path))
            except OSError:
                continue
        got.sort()
        return [p for _, _, p in got[:limit]]


def resolve_place(name: str, places: Dict[str, str], here: Optional[str] = None,
                  on_screen: Optional[Iterable[str]] = None, search: bool = True,
                  roots: Optional[Iterable[str]] = None, budget_ms: float = 600.0,
                  index: Optional["PlaceIndex"] = None) -> Tuple[Optional[str], str, List[str]]:
    """(path, where it came from, other folders of that name). The source is
    "path", "place", "screen", "disk" or "" when nothing was found."""
    raw = (name or "").strip().strip("\"'")
    if " = " in raw or " is at " in raw:
        # a whole line copied from the places shown to the planner ("Mail = /path", "Mail is at /path")
        label, _, tail = raw.partition(" = " if " = " in raw else " is at ")
        tail = tail.strip().strip("\"'")
        if tail.startswith(("/", "~")) and os.path.isdir(os.path.normpath(os.path.expanduser(tail))):
            return os.path.normpath(os.path.expanduser(tail)), "path", []
        raw = label.strip().strip("\"'") or raw
    if raw.startswith(("/", "~")):
        p = os.path.normpath(os.path.expanduser(raw))
        return (p, "path", []) if os.path.isdir(p) else (None, "", [])
    want = _key(raw)
    if not want:
        return None, "", []
    seen = []  # type: List[str]
    known = list(places.items())
    if here:
        known.append(('window ""', here))
    for label, path in reversed(known):          # the place seen last comes first
        m = re.search(r'window "(.*)"$', label or "")
        title = _key(m.group(1)) if m else ""
        if not path or path in seen or os.path.isfile(path):   # a document's window is not a folder
            continue
        if _key(os.path.basename(path.rstrip("/"))) == want or title == want:
            seen.append(path)
    if seen:
        return seen[0], "place", seen[1:]
    for p in on_screen or ():
        if p and _key(os.path.basename(p.rstrip("/"))) == want and os.path.isdir(p) and p not in seen:
            seen.append(p)
    if seen:
        return seen[0], "screen", seen[1:]
    if search:
        rs = [r for r in (roots if roots is not None else [os.path.expanduser("~")]) if os.path.isdir(r)]
        ready = index is not None and bool(index.built)
        # A folder made a moment ago comes first: the index cannot have it yet.
        fresh = [p for _, p in sorted(recent_trail(want, rs, 40.0 if ready else min(150.0, budget_ms / 4.0)),
                                      reverse=True)]
        if ready:
            found = fresh + [p for p in index.lookup(want) if p not in fresh]
            if found:
                return found[0], "disk", found[1:]
            if time.monotonic() - index.built < 900:
                return None, "", []      # the home folder was read a moment ago: it is not there
        elif fresh:
            return fresh[0], "disk", fresh[1:]
        found = find_folder(want, rs, budget_ms=budget_ms)
        if found:
            return found[0], "disk", found[1:]
    return None, "", []
