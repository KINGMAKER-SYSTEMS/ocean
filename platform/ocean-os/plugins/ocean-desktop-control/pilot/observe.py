"""Turn the helper's view of the screen into a compact observation.

The candidate list is general: it is built from whatever the Accessibility tree
reports, with no knowledge of particular apps."""

import hashlib
import collections
import json
import re
import time
import unicodedata
from typing import Any, Dict, List, Optional, Tuple

from .deskd_client import NotFound

# Roles that are worth offering to the planner even without advertised actions.
INTERACTIVE_ROLES = frozenset([
    "AXButton", "AXCheckBox", "AXRadioButton", "AXPopUpButton", "AXMenuButton",
    "AXMenuItem", "AXMenuBarItem", "AXTextField", "AXTextArea", "AXSecureTextField",
    "AXComboBox", "AXSearchField", "AXSlider", "AXIncrementor", "AXLink", "AXTab",
    "AXTabGroup", "AXRow", "AXCell", "AXDisclosureTriangle", "AXColorWell",
    "AXSwitch", "AXToggle", "AXSegmentedControl", "AXOutlineRow", "AXStaticText",
    "AXImage", "AXList", "AXTable", "AXOutline", "AXScrollArea", "AXWebArea",
])
TEXT_ROLES = frozenset(["AXTextField", "AXTextArea", "AXComboBox", "AXSearchField",
                        "AXSecureTextField"])
PASSIVE_ROLES = frozenset(["AXStaticText", "AXImage", "AXList", "AXTable", "AXOutline",
                           "AXScrollArea", "AXWebArea", "AXGroup", "AXUnknown"])
LABEL_MAX = 48

# ---------------------------------------------------------------------------
# Screen text is data. Anything read off the screen (titles, labels, values,
# paths, app names) is made single-line before it reaches a prompt, the
# action history, a note, a caption or the journal, so it cannot start a line
# of its own that looks like the pilot's own text ("Note: ...").
# ---------------------------------------------------------------------------

_NEWLINES = re.compile("[\r\n\u2028\u2029\x85\x0b\x0c]+")
_CONTROLS = re.compile("[\x00-\x08\x0e-\x1f\x7f-\x84\x86-\x9f\t"
                       "\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]")
_SPACES = re.compile(r"[ \u00a0\u1680\u2000-\u200a\u202f\u205f\u3000]{2,}")
_MARKS = re.compile("\u21b5(?:\\s*\u21b5)+")
NEWLINE_MARK = "\u21b5"


def one_line(s: Any, n: int = 300) -> str:
    """`s` as one bounded line: every line break becomes a visible mark,
    every other control or direction-override character a space, runs are
    collapsed and the result is cut to `n` characters."""
    if s is None:
        return ""
    if not isinstance(s, str):
        s = str(s)
    s = _NEWLINES.sub(NEWLINE_MARK, s)
    s = _CONTROLS.sub(" ", s)
    s = _MARKS.sub(NEWLINE_MARK, s)
    s = _SPACES.sub(" ", s).strip()
    if n and len(s) > n:
        s = s[: n - 1] + "\u2026"
    return s


def short_role(role: str) -> str:
    r = role or "?"
    if r.startswith("AX"):
        r = r[2:]
    return r.lower()


def is_secure(el: Dict[str, Any]) -> bool:
    return bool(el.get("secure")) or el.get("subrole") == "AXSecureTextField" \
        or el.get("role") == "AXSecureTextField"


def label_of(el: Dict[str, Any]) -> str:
    parts = []
    for k in ("title", "description", "placeholder"):
        v = el.get(k)
        if isinstance(v, str) and v.strip() and v.strip() not in parts:
            parts.append(v.strip())
    lab = " / ".join(parts)
    return one_line(lab, 300)


def value_of(el: Dict[str, Any]) -> Optional[str]:
    if is_secure(el):
        return None
    v = el.get("value")
    if v is None or isinstance(v, (dict, list)):
        return None
    if isinstance(v, bool):
        return "on" if v else "off"
    return one_line(v, 4000)


def _clip(s: str, n: int = LABEL_MAX) -> str:
    s = " ".join(s.split())
    return s if len(s) <= n else s[: n - 1] + "\u2026"


class Candidate(object):
    __slots__ = ("idx", "id", "role", "subrole", "label", "value", "enabled", "focused",
                 "selected", "secure", "frame", "center", "actions", "long_value", "in_dialog", "path",
                 "selection", "keyboard", "styles", "styles_more", "grid", "editing")

    def __init__(self, idx, el, label=None, long_value=False):
        self.idx = idx
        self.id = el.get("id")
        self.role = el.get("role") or "AXUnknown"
        self.subrole = el.get("subrole")
        self.label = one_line(label, 300) if label is not None else label_of(el)
        self.in_dialog = False   # set for an element resolved under a sheet or dialog (ax_at)
        self.grid = False        # a spreadsheet cell, named by its place
        self.editing = False     # such a cell, open for editing: the caret is in its text
        self.value = value_of(el)
        self.long_value = long_value
        self.enabled = el.get("enabled", True) is not False
        self.focused = bool(el.get("focused"))
        # a text field the helper found by asking the app where the keyboard
        # is (an in-place edit, such as a Finder rename), not in the window walk
        self.keyboard = bool(el.get("keyboard_field"))
        sel = el.get("selection")
        self.selection = one_line(sel, 200) if isinstance(sel, str) and sel and not is_secure(el) else None
        # the text runs that are not plain (bold, italic, underlined, another
        # size), when the helper could read them: [] means it read all plain text
        st = el.get("styles")
        self.styles = [r for r in st if isinstance(r, dict)][:40] if isinstance(st, list) and not is_secure(el) else None
        self.styles_more = bool(el.get("styles_more"))
        self.selected = bool(el.get("selected"))
        self.secure = is_secure(el)
        f = el.get("frame") or [0, 0, 0, 0]
        self.frame = [float(f[0]), float(f[1]), float(f[2]), float(f[3])]
        self.center = (self.frame[0] + self.frame[2] / 2.0, self.frame[1] + self.frame[3] / 2.0)
        self.actions = list(el.get("actions") or [])
        # the file or folder a Finder item stands for, when the helper reports it
        pth = el.get("path")
        self.path = pth if isinstance(pth, str) and pth.startswith("/") and len(pth) < 2000 else None

    @property
    def is_text(self) -> bool:
        return self.role in TEXT_ROLES or self.secure

    def to_dict(self) -> Dict[str, Any]:
        return {"idx": self.idx, "id": self.id, "role": self.role, "label": self.label,
                "enabled": self.enabled, "focused": self.focused, "secure": self.secure,
                "center": [round(self.center[0], 1), round(self.center[1], 1)]}


# Containers say nothing on their own: they are listed only when they carry a
# name, or text of their own descendants (a table row is its cells' text).
CONTAINER_ROLES = frozenset(["AXRow", "AXOutlineRow", "AXCell", "AXGroup", "AXScrollArea", "AXList",
                             "AXTable", "AXOutline", "AXWebArea", "AXSplitGroup", "AXTabGroup",
                             "AXLayoutArea", "AXUnknown", "AXImage", "AXToolbar", "AXSplitter",
                             "AXLayoutItem", "AXBrowser", "AXColumn", "AXSheet", "AXDrawer"])
READABLE_ROLES = frozenset(["AXStaticText", "AXHeading"])
ROW_ROLES = frozenset(["AXRow", "AXOutlineRow"])
SUBROLE_LABELS = {"AXCloseButton": "close window", "AXMinimizeButton": "minimize window",
                  "AXZoomButton": "zoom window", "AXFullScreenButton": "full screen",
                  "AXIncrementArrow": "increment", "AXDecrementArrow": "decrement",
                  "AXSearchField": "search", "AXToolbarButton": "toolbar"}
WEAK_ACTIONS = frozenset(["AXShowMenu", "AXScrollToVisible", "AXShowDefaultUI", "AXShowAlternateUI",
                          "AXRaise", "AXScrollUpByPage", "AXScrollDownByPage", "AXScrollLeftByPage",
                          "AXScrollRightByPage"])
MAX_READABLE = 40           # free-standing text lines offered per observation
READING_MAX = 260           # characters of one piece of static text shown whole
READING_BUDGET = 3000       # and of all of them in one look, beyond their first 48 each
LONG_VALUE_MAX = 1500       # characters of the main text area shown to the planner


def _own_text(el: Dict[str, Any]) -> str:
    return label_of(el) or (value_of(el) or "")


def _descendant_text(el_id, children: Dict[Any, List[Dict[str, Any]]], used: set,
                     limit: int = 3, depth: int = 5) -> str:
    """Text found beneath an element, in reading order: what a row, cell or
    unnamed button shows on screen."""
    out = []  # type: List[str]
    stack = [(c, 1) for c in reversed(children.get(el_id, []))]
    while stack and len(out) < limit:
        el, d = stack.pop()
        if is_secure(el):
            continue
        t = _own_text(el).strip()
        if t and el.get("role") not in ("AXScrollBar", "AXValueIndicator"):
            if t not in out:
                out.append(t)
            used.add(el.get("id"))
            continue
        if d < depth:
            stack.extend((c, d + 1) for c in reversed(children.get(el.get("id"), [])))
    return " | ".join(out)


GRID_EMPTY_ROWS = 2      # empty rows shown below the last row that holds something
GRID_EMPTY_COLS = 1      # empty columns shown to the right of the last column that holds something
GRID_CELLS_MAX = 80
GRID_EXTRA_MAX = 600     # empty cells kept out of the list but reachable by name
# Words an app adds to a cell's name that say what kind of cell it is, not what is in it
# (iWork: "January, Row header cell"; a header cell with nothing in it is just those words).
CELL_NOISE = re.compile(r",?\s*(?:(?:column|row) header cell|is editing)", re.I)
CELL_EDITING = re.compile(r"(?:^|,\s*)is editing(?:,|$)", re.I)


def _col_name(i: int) -> str:
    s = ""
    i += 1
    while i > 0:
        i, r = divmod(i - 1, 26)
        s = chr(65 + r) + s
    return s


def _cluster(vals: List[float], tol: float = 3.0) -> List[float]:
    out = []   # type: List[float]
    for v in sorted(vals):
        if not out or v - out[-1] > tol:
            out.append(v)
    return out


def _slot(v: float, marks: List[float], tol: float = 3.0) -> int:
    for i, m in enumerate(marks):
        if abs(v - m) <= tol:
            return i
    return min(range(len(marks)), key=lambda i: abs(marks[i] - v)) if marks else 0


def grid_cells(els: List[Dict[str, Any]], by_id: Dict[Any, Dict[str, Any]]):
    """Cells laid out as a grid directly in a table (a spreadsheet), as
    opposed to the cells of list rows: ({cell id: name or None}, ids to leave
    out). A kept cell is named by its place, "B3: text" or "B3 (empty)": the
    column's own letter where the table says it, else its position among the
    columns on screen, and its position among the rows on screen. Empty cells
    are kept only next to what is filled in, so a blank sheet costs two lines
    and not hundreds; from any cell the keyboard reaches the rest."""
    tables = {}   # type: Dict[Any, List[Dict[str, Any]]]
    direct = set()
    for el in els:
        if el.get("role") != "AXCell":
            continue
        f = el.get("frame")
        if not f or len(f) < 4 or f[2] <= 0 or f[3] <= 0:
            continue
        anc, hops = by_id.get(el.get("parent")), 0
        while anc is not None and anc.get("role") != "AXTable" and hops < 3:
            anc, hops = by_id.get(anc.get("parent")), hops + 1
        if anc is None or anc.get("role") != "AXTable":
            continue
        tables.setdefault(anc.get("id"), []).append(el)
        if hops == 0:
            direct.add(anc.get("id"))
    names, skip = {}, set()   # type: Dict[Any, Optional[str]], set
    unlisted = {}             # type: Dict[Any, str]
    for tid, cells in tables.items():
        if tid not in direct:
            # rows of cells: the rows already say it. A web table also lists every cell
            # again under its columns; those say nothing new and double the list.
            parents = [(by_id.get(c.get("parent")) or {}).get("role") for c in cells]
            if "AXRow" in parents and "AXColumn" in parents:
                for c, pr in zip(cells, parents):
                    if pr == "AXColumn":
                        names[c.get("id")] = None
                skip.update(el.get("id") for el in els if el.get("role") == "AXColumn" and el.get("parent") == tid)
            continue
        xs = _cluster([c["frame"][0] for c in cells])
        ys = _cluster([c["frame"][1] for c in cells])
        letters = {}
        tops = []
        for el in els:
            if el.get("role") in ("AXColumn", "AXRow") and el.get("parent") == tid:
                skip.add(el.get("id"))
                t = (el.get("title") or "").strip()
                f = el.get("frame")
                if el.get("role") == "AXColumn" and f and len(f) >= 4 and f[2] > 0 and f[3] > 0:
                    tops.append(f[1])
                    k = _slot(f[0], xs)
                    if 1 <= len(t) <= 2 and t.isalpha() and t.isupper() and xs and abs(xs[k] - f[0]) <= 3.0:
                        letters[k] = t
        # Rows are counted from the top of the table, not from the first row that happens to
        # be listed: an app can leave its header row out of the cells (Numbers does once the
        # table has the keyboard), and a column still starts where row 1 starts.
        heights = sorted(c["frame"][3] for c in cells)
        height = heights[len(heights) // 2] if heights else 0
        above = int(round((ys[0] - min(tops)) / height)) if tops and ys and height > 0 else 0
        above = max(0, min(above, 50))
        placed = []
        for c in cells:
            col, row = _slot(c["frame"][0], xs), _slot(c["frame"][1], ys) + above
            raw = label_of(c) or (value_of(c) or "")
            text = one_line(CELL_NOISE.sub("", raw).strip(" ,"), 80)
            placed.append((row, col, c, text, bool(CELL_EDITING.search(raw))))
        filled = [(r, k) for r, k, _, t, _e in placed if t]
        last_r = max([r for r, _ in filled] or [above - 1])
        last_c = max([k for _, k in filled] or [-1])
        kept = 0
        for row, col, c, text, editing in sorted(placed, key=lambda t: (0 if t[3] else 1, t[0], t[1])):
            near = row <= last_r + GRID_EMPTY_ROWS and col <= max(last_c, 0) + (GRID_EMPTY_COLS if last_c >= 0 else 0)
            place = "%s%d" % (letters.get(col) or _col_name(col), row + 1)
            if not (text or editing or near or c.get("focused") or c.get("selected")) or kept >= GRID_CELLS_MAX:
                names[c.get("id")] = None
                if not text:
                    unlisted[c.get("id")] = place
                continue
            kept += 1
            if editing:
                names[c.get("id")] = "%s (being edited: what you type goes here)" % place
            else:
                names[c.get("id")] = "%s: %s" % (place, text) if text else "%s (empty)" % place
    return names, skip, unlisted


def build_candidates(snapshot: Dict[str, Any], cap: int = 120, extra: Optional[List["Candidate"]] = None) -> List[Candidate]:
    """The numbered list the planner chooses from: controls with a name, rows
    and cells named by their text, text fields, and free-standing readable
    text. Unnamed containers and duplicates are left out, because every extra
    line costs the planner time on every step."""
    els = [e for e in (snapshot.get("elements") or []) if isinstance(e, dict)]
    children = {}  # type: Dict[Any, List[Dict[str, Any]]]
    by_id = {}
    for el in els:
        by_id[el.get("id")] = el
        children.setdefault(el.get("parent"), []).append(el)
    used = set()   # text consumed as the name of an element above it
    picked = []    # (order, el, label)
    kept_ids = set()
    grid, grid_skip, grid_unlisted = grid_cells(els, by_id)
    for order, el in enumerate(els):
        f = el.get("frame")
        if not f or len(f) < 4 or f[2] <= 0 or f[3] <= 0:
            continue
        if el.get("id") in grid_skip:
            continue      # a spreadsheet's column and row holders: its cells say where they are
        if el.get("id") in grid:
            if grid[el.get("id")]:
                picked.append((order, el, grid[el.get("id")]))
                kept_ids.add(el.get("id"))
            continue
        role = el.get("role") or "AXUnknown"
        if role in ("AXWindow", "AXApplication", "AXMenuBar", "AXScrollBar", "AXValueIndicator"):
            continue
        if role in READABLE_ROLES:
            continue   # second pass, once we know which were used as names
        acts = [a for a in (el.get("actions") or []) if a not in WEAK_ACTIONS]
        if role not in INTERACTIVE_ROLES and not acts:
            continue
        label = label_of(el)
        if not label and el.get("subrole") in SUBROLE_LABELS:
            label = SUBROLE_LABELS[el["subrole"]]
        text_field = role in TEXT_ROLES or is_secure(el)
        if role == "AXCell":
            # a cell inside a listed row adds nothing the row does not say
            anc = by_id.get(el.get("parent"))
            if anc is not None and anc.get("id") in kept_ids and anc.get("role") in ROW_ROLES:
                continue
        # rows, cells and real controls are named by the text inside them; a
        # scroll area or group is not, or it would repeat everything it holds
        derive = role in ROW_ROLES or role == "AXCell" or role not in CONTAINER_ROLES or bool(acts)
        if not label and not text_field and derive:
            label = _descendant_text(el.get("id"), children, used,
                                     limit=4 if role in ROW_ROLES else 3)
        if not label and not text_field and value_of(el) is None and not el.get("focused"):
            continue   # nothing to call it by
        if role in CONTAINER_ROLES and not label:
            continue
        picked.append((order, el, label))
        kept_ids.add(el.get("id"))
    readable = 0
    for order, el in enumerate(els):
        if el.get("role") not in READABLE_ROLES or el.get("id") in used:
            continue
        f = el.get("frame")
        if not f or len(f) < 4 or f[2] <= 0 or f[3] <= 0:
            continue
        if not _own_text(el).strip():
            continue
        readable += 1
        if readable > MAX_READABLE:
            break
        picked.append((order, el, None))
    # one line per thing: same role, same words, same place
    seen = set()
    uniq = []
    for order, el, label in picked:
        f = el["frame"]
        key = (el.get("role"), label if label is not None else label_of(el), value_of(el),
               round((f[0] + f[2] / 2.0) / 12.0), round((f[1] + f[3] / 2.0) / 12.0))
        if key in seen:
            continue
        seen.add(key)
        uniq.append((order, el, label))

    def prio(t):
        order, el, label = t
        return (0 if el.get("focused") else 1,
                0 if el.get("enabled", True) is not False else 1,
                0 if el.get("role") not in READABLE_ROLES else 1,
                order)
    uniq.sort(key=prio)
    # What a table holds is what is being worked on. Its cells are few (grid_cells sees to
    # that) and sit deeper in the tree than a sidebar of buttons, so a cut by count dropped
    # them first: half a row was listed and the rest could not be named. They do not count
    # against the cut.
    cells = [t for t in uniq if grid.get(t[1].get("id"))]
    uniq = [t for t in uniq if not grid.get(t[1].get("id"))][:cap] + cells
    # present in the tree's own order, so a sidebar, a toolbar and a file list
    # each stay together instead of interleaving by screen position
    pre = {}
    stack = [e for e in reversed(els) if e.get("parent") not in by_id]
    while stack:
        e = stack.pop()
        if e.get("id") in pre:
            continue
        pre[e.get("id")] = len(pre)
        stack.extend(reversed(children.get(e.get("id"), [])))
    uniq.sort(key=lambda t: (pre.get(t[1].get("id"), 10 ** 9), t[0]))
    # the text area the user is working in is shown at length; others are clipped
    areas = [t[1] for t in uniq if t[1].get("role") == "AXTextArea"]
    main_area = None
    if areas:
        main_area = max(areas, key=lambda e: (1 if e.get("focused") else 0, e["frame"][2] * e["frame"][3]))
    out = [Candidate(i + 1, el, label=label, long_value=(el is main_area))
           for i, (order, el, label) in enumerate(uniq)]
    for c in out:
        c.grid = bool(grid.get(c.id))
        c.editing = c.grid and "(being edited" in (c.label or "")
    if isinstance(extra, list):
        # the empty cells left out of the list: not shown, still there to be named by place
        n = len(out)
        for el in els:
            place = grid_unlisted.get(el.get("id"))
            if place and len(extra) < GRID_EXTRA_MAX:
                n += 1
                c = Candidate(n, el, label="%s (empty)" % place)
                c.grid = True
                extra.append(c)
    return out


FOLD_MIN = 6


def fold_runs(cands) -> Dict[int, Optional[str]]:
    """Positions in the list to leave out of the printed look, each mapped to
    the one line that stands for its run (or None). A run is six or more
    neighbours of one role whose names differ only in a number ("Row 1
    reference tab" to "Row 22 reference tab"): the first two and the last are
    printed, the rest become one line. Their numbers stay valid."""
    out = {}   # type: Dict[int, Optional[str]]

    def shape(c):
        if not c.label or c.value or c.focused or c.selected or not c.enabled or c.role == "AXCell":
            return None
        if not re.search(r"\d", c.label):
            return None
        return (c.role, re.sub(r"\d+", "#", c.label))
    i, n = 0, len(cands)
    while i < n:
        sh = shape(cands[i])
        j = i + 1
        while sh is not None and j < n and shape(cands[j]) == sh:
            j += 1
        if sh is not None and j - i >= FOLD_MIN:
            for k in range(i + 2, j - 1):
                out[k] = None
            out[i + 2] = "  ... %d to %d continue the same way, in order" % (cands[i + 2].idx, cands[j - 2].idx)
        i = j if j > i + 1 else i + 1
    return out


class Frame(object):
    """Mapping between normalised 0..1000 coordinates and screen points."""

    def __init__(self, origin_x, origin_y, w_px, h_px, scale_x=1.0, scale_y=1.0):
        self.ox, self.oy = float(origin_x), float(origin_y)
        self.w, self.h = float(w_px), float(h_px)
        self.sx, self.sy = float(scale_x), float(scale_y)

    @classmethod
    def from_capture(cls, cap: Dict[str, Any]) -> "Frame":
        o = cap.get("origin") or [0, 0]
        return cls(o[0], o[1], cap.get("w", 1), cap.get("h", 1),
                   cap.get("scale_x", 1.0), cap.get("scale_y", 1.0))

    @classmethod
    def from_display(cls, d: Dict[str, Any]) -> "Frame":
        return cls(d.get("x", 0), d.get("y", 0), d.get("w", 1), d.get("h", 1), 1.0, 1.0)

    def to_screen(self, nx: float, ny: float) -> Tuple[float, float]:
        px = max(0.0, min(1000.0, nx)) / 1000.0 * self.w
        py = max(0.0, min(1000.0, ny)) / 1000.0 * self.h
        return (self.ox + px * self.sx, self.oy + py * self.sy)

    def to_norm(self, x: float, y: float) -> Tuple[int, int]:
        px = (x - self.ox) / (self.sx or 1.0)
        py = (y - self.oy) / (self.sy or 1.0)
        return (int(round(px / (self.w or 1.0) * 1000)), int(round(py / (self.h or 1.0) * 1000)))


def earlier_steps(recent: List[str], last: int = 6, max_lines: int = 36, width: int = 110) -> Tuple[int, List[str]]:
    """What a task did before its last few actions, one short line each, oldest first.
    The planner was shown only its last six steps: in a long task it made a folder, forgot
    which files it had found for it, and searched for them seven more times. The same step
    several times in a row is one line with a count. Over max_lines, the first eight (what
    the task set up) and the newest are kept, with a line saying how many are not shown.
    Returns (steps not shown, lines)."""
    old = recent[:-last] if max_lines > 0 and len(recent) > last else []
    folded = []  # type: List[List[Any]]
    for r in old:
        s = one_line(r, width)
        if folded and folded[-1][0] == s:
            folded[-1][1] += 1
        else:
            folded.append([s, 1])
    lines = ["%s%s" % (s, " (%d times in a row)" % n if n > 1 else "") for s, n in folded]
    if len(lines) <= max_lines:
        return 0, lines
    head = min(8, max_lines // 3)
    hidden = len(lines) - max_lines
    return hidden, lines[:head] + ["(%d steps not shown)" % hidden] + lines[len(lines) - (max_lines - head):]


class Observation(object):
    def __init__(self):
        self.ts = time.time()
        self.app = {}            # type: Dict[str, Any]
        self.window = {}         # type: Dict[str, Any]
        self.snapshot_id = None
        self.candidates = []     # type: List[Candidate]
        self.extra = []          # type: List[Candidate]   # a table's unlisted empty cells, named by place
        self.by_idx = {}         # type: Dict[int, Candidate]
        self.apps = []           # type: List[str]
        self.image_b64 = None    # type: Optional[str]
        self.image_hash = None   # type: Optional[str]
        self.frame = None        # type: Optional[Frame]
        self.capture_change = None
        self.signature = ""
        self.changed = None      # type: Optional[bool]
        self.mode_used = "ax"
        self.ms = 0.0
        self.truncated = False
        self.scrolled_out = {}   # type: Dict[str, int]  # items of a web page above and below what is in view
        self.labelled = 0
        self.no_window = False
        self.behind = None       # the app in front, when the look is of a panel that has the keyboard over it
        # {"text", "ids", "whole"} when the snapshot shows a sheet, dialog or
        # alert (see dialog_from_snapshot); None otherwise
        self.dialog = None       # type: Optional[Dict[str, Any]]

    def focused(self) -> Optional[Candidate]:
        for c in self.candidates:
            if c.focused:
                return c
        return None

    def keyboard_in_table(self) -> bool:
        """Whether the keyboard is in a table of cells (a spreadsheet): what is typed
        goes into the chosen cell, with no text field ever taking the keyboard first."""
        f = self.focused()
        if f is None:
            return False
        return f.grid or (f.role == "AXTable" and any(c.grid for c in self.candidates))

    def candidate_at(self, x: float, y: float) -> Optional[Candidate]:
        best = None
        best_area = None
        for c in self.candidates:
            fx, fy, fw, fh = c.frame
            if fx <= x <= fx + fw and fy <= y <= fy + fh:
                if not (c.actions or c.is_text or c.role not in PASSIVE_ROLES):
                    continue
                area = fw * fh
                if best is None or area < best_area:
                    best, best_area = c, area
        return best

    def summary(self) -> Dict[str, Any]:
        return {"app": self.app.get("name"), "window": self.window.get("title"),
                "candidates": len(self.candidates), "mode": self.mode_used,
                "changed": self.changed, "image": self.image_hash,
                "top": [("%s %s" % (short_role(c.role), _clip(c.label or c.value or "", 30))).strip()
                        for c in self.candidates[:12]]}

    def to_text(self, recent: List[str], show_apps: bool, note: Optional[str] = None,
                places: Optional[List[str]] = None, menus: Optional[List[str]] = None,
                said: Optional[List[str]] = None, changes: Optional[List[str]] = None,
                kept: Optional[List[Tuple[str, str]]] = None, working: Optional[str] = None,
                earlier: int = 0, saw: Optional[List[str]] = None) -> str:
        lines = []
        lines.append("Frontmost app: %s" % (one_line(self.app.get("name"), 100) or "?"))
        if self.behind:
            lines.append("This is a panel over %s and it has the keyboard: what you type goes here. key escape closes it."
                         % (one_line(self.behind.get("name"), 100) or "the app in front"))
        if menus:
            lines.append("Menus: %s" % ", ".join(one_line(m, 40) for m in menus[:14]))
        if self.no_window:
            lines.append("Window: none. This app has no open window; use its menus or a shortcut.")
        else:
            where = one_line(self.window.get("document"), 1000)
            lines.append("Window: %s%s" % (one_line(self.window.get("title"), 300) or "(untitled)",
                                           " (location: %s)" % where if where else ""))
        if places:
            lines.append("Places seen earlier in this task:")
            lines.extend("  " + one_line(p, 1200) for p in places[-5:])
        if show_apps and self.apps:
            lines.append("Running apps: %s" % ", ".join(one_line(a, 100) for a in self.apps[:40]))
        if self.changed is not None:
            lines.append("Screen changed since last action: %s" % ("yes" if self.changed else "NO"))
        if changes:
            lines.append("What changed since your last reply:")
            lines.extend("  " + one_line(x, 600) for x in changes[:8])
        if said:
            lines.append("What you said after earlier looks (your own notes; what you read then still holds):")
            lines.extend("  " + one_line(x, 200) for x in said[-12:])
        if working:
            lines.append("Your working from an earlier reply (kept for you: use it, do not work it out again):")
            lines.extend("  " + one_line(x, 160) for x in working.split("\n")[:16])
        if kept:
            lines.append("Text you saw earlier in this task in other windows (kept for you: no need to go back and look):")
            for where, text in kept:
                lines.append("  [%s]" % one_line(where, 120))
                lines.extend("    " + one_line(x, 400) for x in re.split("[\n\u21b5]", text) if x.strip())
        if saw:
            lines.append("What your looks have shown in this task, as it was then (kept for you: work from this, do not "
                         "look again to recall it):")
            lines.extend("  " + one_line(x, 900) for x in saw)
        if recent:
            hidden, older = earlier_steps(recent, 6, earlier)
            if older:
                lines.append("Earlier in this task, oldest first (you already did these; do not do one again unless "
                             "the screen shows it did not hold):")
                lines.extend("  " + x for x in older)
            lines.append("Last actions:")
            lines.extend("  " + one_line(r, 400) for r in recent[-6:])
        if note:
            lines.append("Note: " + one_line(note, 3000))
        fr = self.frame if self.image_b64 else None
        lines.append("Elements (number role \"name\" =value flags%s):"
                     % (" @x,y in 0-1000 screenshot coords" if fr is not None else ""))
        if self.extra:
            lines.append("The table has more empty cells than are listed: use any by its place, e.g. click \"%s\"."
                         % (self.extra[len(self.extra) // 2].label or "").split(" ", 1)[0])
        reading = READING_BUDGET
        folded = fold_runs(self.candidates)
        for pos, c in enumerate(self.candidates):
            if pos in folded:
                if folded[pos]:
                    lines.append(folded[pos])
                continue
            s = "%d %s" % (c.idx, short_role(c.role))
            if c.label:
                room = 110 if c.role in ROW_ROLES else LABEL_MAX
                if c.role in READABLE_ROLES and len(c.label) > room and reading > 0:
                    room = min(READING_MAX, room + reading)     # text is there to be read, not just found
                    reading -= min(len(c.label), room) - LABEL_MAX
                s += ' "%s"' % _clip(c.label, room)
            if c.value:
                room = LONG_VALUE_MAX if c.long_value else 60
                if c.role in READABLE_ROLES and not c.long_value and len(c.value) > room and reading > 0:
                    room = min(READING_MAX, room + reading)
                    reading -= min(len(c.value), room) - 60
                s += " =%s" % _clip(c.value, room)
            if c.selection:
                s += ' [selected text: "%s"]' % _clip(c.selection, 80)
            flags = []
            if not c.enabled:
                flags.append("disabled")
            if c.focused:
                flags.append("has the keyboard: a name being edited, type goes here" if c.keyboard else "focused")
            if c.selected:
                flags.append("selected")
            if c.secure:
                flags.append("secure")
            if flags:
                s += " (" + ",".join(flags) + ")"
            if fr is not None:
                nx, ny = fr.to_norm(c.center[0], c.center[1])
                s += " @%d,%d" % (nx, ny)
            lines.append(s)
            fmt = formatting_of(c)
            if fmt:
                lines.append("    " + fmt)
        if not self.candidates:
            lines.append("  (no accessible elements; use the screenshot)" if self.image_b64
                         else "  (no accessible elements)")
        if self.truncated:
            lines.append("(list truncated)")
        if self.scrolled_out:
            lines.append("(Only what is in view is listed. The page goes on %s: scroll, or key cmd+f to find words in it.)"
                         % " and ".join(k for k in ("above", "below") if self.scrolled_out.get(k)))
        return "\n".join(lines)


def clean_app(app: Any) -> Dict[str, Any]:
    d = dict(app) if isinstance(app, dict) else {}
    for k in ("name", "bundle_id"):
        if d.get(k) is not None:
            d[k] = one_line(d[k], 200)
    return d


def clean_window(w: Any) -> Dict[str, Any]:
    d = dict(w) if isinstance(w, dict) else {}
    if d.get("title") is not None:
        d["title"] = one_line(d["title"], 300)
    if d.get("document") is not None:
        d["document"] = one_line(d["document"], 1000)
    for k in ("role", "subrole"):
        if d.get(k) is not None:
            d[k] = one_line(d[k], 60)
    return d


# ---------------------------------------------------------------------------
# dialogs and identity
# ---------------------------------------------------------------------------

DIALOG_SUBROLES = frozenset(["AXDialog", "AXSystemDialog"])
DIALOG_TEXT_ROLES = frozenset(["AXStaticText", "AXHeading", "AXButton"])
# file lists and the like inside a panel are content, not the dialog's message
DIALOG_SKIP_ROLES = frozenset(["AXRow", "AXOutlineRow", "AXCell", "AXOutline", "AXTable", "AXList",
                               "AXBrowser", "AXColumn", "AXTextField", "AXTextArea", "AXComboBox",
                               "AXPopUpButton", "AXSearchField"])
WINDOW_BUTTON_SUBROLES = frozenset(["AXCloseButton", "AXMinimizeButton", "AXZoomButton",
                                    "AXFullScreenButton"])


def _dialog_text(els: List[Dict[str, Any]], title: str = "") -> str:
    parts = [title] if title else []
    for el in els:
        if el.get("role") not in DIALOG_TEXT_ROLES or is_secure(el):
            continue
        if el.get("subrole") in WINDOW_BUTTON_SUBROLES:
            continue
        t = _own_text(el)
        if t and t not in parts:
            parts.append(t)
    return one_line(" | ".join(parts), 2000)


def dialog_from_snapshot(snap: Dict[str, Any]) -> Optional[Dict[str, Any]]:
    """The sheet, dialog or alert a snapshot shows, from roles alone:
    {"text": title, static text and button labels; "ids": its element ids;
    "whole": True when the whole focused window is the dialog}. None if the
    snapshot carries no such role (risk.dialog_of then tries the shape of the
    element list)."""
    els = [e for e in (snap.get("elements") or []) if isinstance(e, dict)]
    w = snap.get("window") or {}
    if isinstance(w, dict) and (w.get("subrole") in DIALOG_SUBROLES or w.get("role") == "AXSheet"):
        return {"text": _dialog_text(els, w.get("title") or ""),
                "ids": set(e.get("id") for e in els), "whole": True}
    children = {}  # type: Dict[Any, List[Dict[str, Any]]]
    for el in els:
        children.setdefault(el.get("parent"), []).append(el)
    for el in els:
        if el.get("role") == "AXSheet" or el.get("subrole") in DIALOG_SUBROLES:
            inside = []
            ids = set([el.get("id")])
            stack = list(children.get(el.get("id"), []))
            while stack:
                e = stack.pop()
                ids.add(e.get("id"))
                if e.get("role") in DIALOG_SKIP_ROLES:
                    stack.extend(children.get(e.get("id"), []))
                    continue
                inside.append(e)
                stack.extend(children.get(e.get("id"), []))
            # keep reading order
            order = {id(e): i for i, e in enumerate(els)}
            inside.sort(key=lambda e: order.get(id(e), 0))
            skipped = set()
            for e in els:
                if e.get("id") in ids and e.get("role") in DIALOG_SKIP_ROLES:
                    skipped.add(e.get("id"))
            # text under a skipped container (a file name in a list) is left out
            text_els = [e for e in inside if not _under(e, skipped, {x.get("id"): x for x in els})]
            return {"text": _dialog_text(text_els, label_of(el)), "ids": ids, "whole": False}
    return None


def _under(el: Dict[str, Any], skipped: set, by_id: Dict[Any, Dict[str, Any]]) -> bool:
    p = el.get("parent")
    seen = 0
    while p is not None and seen < 100:
        if p in skipped:
            return True
        parent = by_id.get(p)
        p = parent.get("parent") if parent else None
        seen += 1
    return False


def same_element(a: "Candidate", b: "Candidate", tol: float = 6.0) -> bool:
    """Identity across two snapshots: same role, same name, frame within
    `tol` points on every side."""
    if a is None or b is None:
        return a is None and b is None
    if a.role != b.role or (a.label or "") != (b.label or ""):
        return False
    return all(abs(x - y) <= tol for x, y in zip(a.frame, b.frame))


def match_candidate(orig: "Candidate", ob: "Observation", tol: float = 6.0) -> Optional["Candidate"]:
    """The one element of `ob` that is `orig` (see same_element), or None
    when there is no such element or more than one."""
    found = [c for c in ob.candidates if same_element(orig, c, tol)]
    if len(found) == 1:
        return found[0]
    if not found and orig is not None and orig.role in ROW_ROLES and (orig.label or "").strip():
        # A list that scrolled (a click on a row half out of view does that)
        # moves every row. A row is its text: the one row of the new look with
        # exactly this text, every column of it, is the same item.
        same = [c for c in ob.candidates if c.role == orig.role and (c.label or "") == orig.label]
        if len(same) == 1:
            return same[0]
        # A row's other columns change under it: a folder's date moves on when a file is dropped
        # into it, and the next drop then found no such row. A row's name is its first column;
        # the one row of that name is the same item.
        name = orig.label.split(" | ", 1)[0].strip()
        if not same and name and " | " in orig.label:
            same = [c for c in ob.candidates if c.role == orig.role
                    and (c.label or "").split(" | ", 1)[0].strip() == name]
            if len(same) == 1:
                return same[0]
    return None


_PLAIN_QUOTES = {0x201c: '"', 0x201d: '"', 0x201e: '"', 0x2018: "'", 0x2019: "'", 0x00ab: '"', 0x00bb: '"'}


def _norm_name(s: Any) -> str:
    s = unicodedata.normalize("NFKC", s if isinstance(s, str) else "").replace("\u2026", "...")
    # a menu shows Compress \u201cImages\u201d; a planner types Compress "Images"
    s = s.translate(_PLAIN_QUOTES)
    s = re.sub(r"\s+", " ", s).strip().strip("\"'").strip().casefold()
    while s.endswith("..."):
        s = s[:-3].rstrip()
    return s.rstrip(":").rstrip()


def find_named(ob: "Observation", name: str, role: Optional[str] = None
               ) -> Tuple[Optional["Candidate"], List["Candidate"]]:
    """The element the planner means by a name: (the one element, or None;
    the elements that share the best kind of match). An exact name beats an
    unnamed element showing exactly that text, which beats a name that starts
    with it, which beats a name that contains it. Among equals the role asked
    for, then enabled ones, then ones that can be pressed, are preferred; a
    control and its own caption count as one."""
    want = _norm_name(name)
    if not want:
        return None, []
    role = re.sub(r"[^a-z]", "", (role or "").casefold())
    tiers = ([], [], [], [])  # type: Tuple[List[Candidate], ...]
    for c in ob.candidates:
        lab = _norm_name(c.label)
        val = _norm_name(c.value) if isinstance(c.value, str) and not c.secure else ""
        # a list row is labelled with all its columns ("Reports | 3 items | Today"):
        # its name is the first one, so a sidebar entry and a file row both
        # called Reports are two things with that name, not one exact match
        first = _norm_name(c.label.split(" | ", 1)[0]) if c.role in ROW_ROLES and " | " in (c.label or "") else ""
        if lab == want or (first and first == want):
            tiers[0].append(c)
        elif not lab and val == want:
            tiers[1].append(c)
        elif lab.startswith(want) and (len(lab) == len(want) or not lab[len(want)].isalnum()):
            tiers[2].append(c)
        elif len(want) >= 3 and want in lab:
            tiers[3].append(c)
    for t in tiers:
        if not t:
            continue
        for keep in ((lambda c: role and role in short_role(c.role).replace(" ", "")),
                     (lambda c: c.enabled),
                     (lambda c: bool(c.actions) and c.role != "AXStaticText")):
            if len(t) > 1:
                some = [c for c in t if keep(c)]
                if some:
                    t = some
        if len(t) > 1 and all(_inside(c.center, t[0].frame) or _inside(t[0].center, c.frame) for c in t[1:]):
            t = t[:1]
        return (t[0] if len(t) == 1 else None), t
    # A cell is named by its place, however the rest is written: "B4", "B4 (empty)" for a
    # cell that has since been filled, "B4: old text" for one that has since changed.
    m = CELL_NAMED.match(name.strip())
    if m:
        place = m.group(1).upper()
        for c in list(ob.candidates) + list(getattr(ob, "extra", None) or []):
            if c.grid and re.split(r"[ :]", c.label or "", 1)[0] == place:
                return c, [c]
    return None, []


CELL_PLACE = re.compile(r"^[A-Za-z]{1,2}[0-9]{1,4}$")
CELL_NAMED = re.compile(r"^([A-Za-z]{1,2}[0-9]{1,4})(?:\s*\(.*\)|\s*:.*)?$", re.S)


def _inside(pt: Tuple[float, float], fr: List[float]) -> bool:
    return fr[0] <= pt[0] <= fr[0] + fr[2] and fr[1] <= pt[1] <= fr[1] + fr[3]


def formatting_of(c: "Candidate") -> str:
    """One line on how a text area's text is formatted, from the styled runs
    the helper read: what is bold, italic, underlined, struck through or in
    another size. "" when the helper did not read them."""
    if c.styles is None:
        return ""
    if not c.styles:
        return "formatting: none, all of it is plain text"
    kinds = collections.OrderedDict()   # type: Dict[str, List[str]]
    for r in c.styles:
        k = [w for w in ("bold", "italic", "underline", "strike") if r.get(w)]
        if isinstance(r.get("size"), (int, float)) and not isinstance(r.get("size"), bool):
            k.append("%g pt" % r["size"])
        text = one_line(r.get("text"), 60)
        if k and text:
            kinds.setdefault(" ".join(k), []).append(text)
    parts = []
    for k, texts in kinds.items():
        more = len(texts) - 8
        parts.append("%s: %s%s" % (k, ", ".join('"%s"' % t for t in texts[:8]), " and %d more" % more if more > 0 else ""))
    if not parts:
        return ""
    return "formatting: %s%s. The rest is plain." % ("; ".join(parts), " (more further down)" if c.styles_more else "")


def items_of(ob: "Observation") -> Dict[str, Any]:
    """What a look showed, kept so the next look can say what changed: the
    app, the window and every named element (with its value, if it has both
    a name and a value)."""
    names = {}   # type: Dict[Tuple[str, str], int]
    values = {}  # type: Dict[Tuple[str, str], Optional[str]]
    formats = [formatting_of(c) for c in ob.candidates if c.styles is not None]
    for c in ob.candidates:
        text = c.label or c.value
        if not text:
            continue
        k = (short_role(c.role), _clip(text, 60))
        names[k] = names.get(k, 0) + 1
        if c.label and c.value is not None and not c.secure:
            values[k] = None if k in values else _clip(c.value, 60)   # None: the name is not unique
    return {"app": ob.app.get("name"), "window": ob.window.get("title"), "names": names, "values": values,
            "cut": bool(ob.truncated) or len(ob.candidates) >= CHANGES_CAP, "sig": ob.signature or None,
            "formats": formats}


CHANGES_CAP = 400
NOTHING_CHANGED = "Nothing. The screen is exactly as it was before your last reply: do not send the same commands again."


def _name(k: Tuple[str, str]) -> str:
    return '%s "%s"' % (k[0], k[1])


def changes_between(prev: Optional[Dict[str, Any]], cur: Dict[str, Any], limit: int = 6) -> List[str]:
    """Plain lines on what differs from the look the planner last saw, so it
    can judge whether its step worked without clicking around to check.
    Nothing when there is no earlier look. When either list was cut short
    only the app and window are compared: a cut list makes things look gone."""
    if not prev:
        return []
    out = []
    if (prev.get("app") or "") != (cur.get("app") or ""):
        return ['In front now: %s (it was %s).' % (cur.get("app") or "?", prev.get("app") or "?")]
    if (prev.get("window") or "") != (cur.get("window") or ""):
        out.append('The window is now "%s" (it was "%s").' % (_clip(cur.get("window") or "", 80), _clip(prev.get("window") or "", 80)))
    if prev.get("cut") or cur.get("cut"):
        if not out and prev.get("sig") and prev.get("sig") == cur.get("sig"):
            return [NOTHING_CHANGED]
        return out
    pn, cn = prev.get("names") or {}, cur.get("names") or {}
    appeared = [k for k in cn if cn[k] > pn.get(k, 0)]
    gone = [k for k in pn if pn[k] > cn.get(k, 0)]
    if len(appeared) + len(gone) > 60:
        return out or ["Most of the window changed."]
    pv, cv = prev.get("values") or {}, cur.get("values") or {}
    changed = [k for k in cv if k in pv and cv[k] is not None and pv[k] is not None and cv[k] != pv[k]]
    for title, keys in (("Appeared", appeared), ("Gone", gone)):
        # a list row and the name field inside it are one thing: name it once
        in_rows = set(k[1].split(" | ")[0] for k in keys if k[0] == "row")
        keys = [k for k in keys if not (k[0] == "textfield" and k[1] in in_rows)]
        if keys:
            more = len(keys) - limit
            out.append("%s: %s%s." % (title, ", ".join(_name(k) for k in keys[:limit]), " and %d more" % more if more > 0 else ""))
    for k in changed[:limit]:
        out.append('%s now holds "%s" (it held "%s").' % (_name(k), cv[k], pv[k]))
    pf, cf = prev.get("formats"), cur.get("formats")
    if isinstance(pf, list) and isinstance(cf, list) and len(pf) == len(cf) == 1 and pf != cf and cf[0]:
        out.append("The text's %s" % _clip(cf[0], 300))
    if not out and prev.get("sig") and prev.get("sig") == cur.get("sig"):
        # not one element, value, focus or selection differs: the step did nothing here
        return [NOTHING_CHANGED]
    return out


def signature_of(snapshot: Dict[str, Any]) -> str:
    h = hashlib.sha1()
    app = (snapshot.get("app") or {}).get("bundle_id") or (snapshot.get("app") or {}).get("name") or ""
    h.update(str(app).encode())
    h.update(str((snapshot.get("window") or {}).get("title")).encode())
    for el in snapshot.get("elements") or []:
        h.update(("%s|%s|%s|%s|%s|%s|%s;" % (el.get("role"), el.get("title"), el.get("description"),
                                              "" if is_secure(el) else el.get("value"),
                                              el.get("focused"), el.get("enabled"),
                                              "" if is_secure(el) else (el.get("selection") or ""))
                  ).encode("utf-8", "replace"))
        if isinstance(el.get("styles"), list) and not is_secure(el):
            # bold applied to a selection changes no text: it is still a change
            h.update(json.dumps(el["styles"], sort_keys=True, default=str).encode("utf-8", "replace"))
    return h.hexdigest()[:16]


def observe(client, mode: str, cap: int, sparse_threshold: int, want_image: bool,
            want_apps: bool, prev_signature: Optional[str], display_frame: Optional[Frame],
            capture_max_width: int = 1280, had_capture: bool = False) -> Observation:
    """One observation through the helper. `want_image` forces a capture."""
    t0 = time.monotonic()
    ob = Observation()
    try:
        snap = client.call("ax_snapshot", {"scope": "focused_window", "interactive_only": False,
                                           "max_nodes": 700})
    except NotFound:
        # Every window closed is an ordinary state, not a fault: offer the
        # app's menu bar so the planner can open or create something.
        snap = client.call("ax_snapshot", {"scope": "menu_bar", "interactive_only": False,
                                           "max_nodes": 300})
        ob.no_window = True
    snap = snap or {}
    ob.snapshot_id = snap.get("snapshot_id")
    ob.app = clean_app(snap.get("app"))
    if isinstance(snap.get("behind"), dict):
        ob.behind = clean_app(snap.get("behind"))
    ob.window = clean_window(snap.get("window"))
    ob.truncated = bool(snap.get("truncated"))
    out = snap.get("scrolled_out")
    ob.scrolled_out = {k: int(v) for k, v in out.items() if k in ("above", "below")} if isinstance(out, dict) else {}
    ob.extra = []
    ob.candidates = build_candidates(snap, cap, ob.extra)
    ob.dialog = dialog_from_snapshot(snap)
    ob.by_idx = {c.idx: c for c in ob.candidates}
    ob.by_idx.update((c.idx, c) for c in ob.extra)
    ob.labelled = sum(1 for c in ob.candidates if c.label)
    ob.signature = signature_of(snap)
    if prev_signature is not None:
        ob.changed = ob.signature != prev_signature
    take_image = mode == "vision" or want_image or (
        mode == "auto" and ob.labelled < sparse_threshold)
    if take_image:
        cap_res = client.call("capture", {"max_width": capture_max_width, "format": "jpeg",
                                          "quality": 0.6, "out": "b64"}) or {}
        ob.image_b64 = cap_res.get("b64")
        if not ob.image_b64 and cap_res.get("path"):
            try:
                from .model import b64_of_file
                ob.image_b64 = b64_of_file(cap_res["path"])
            except OSError:
                ob.image_b64 = None
        if ob.image_b64:
            ob.image_hash = "sha256:" + hashlib.sha256(ob.image_b64.encode("ascii")).hexdigest()[:16]
        ob.frame = Frame.from_capture(cap_res)
        ob.capture_change = cap_res.get("change")
        # `change` is 1 on a display's first capture, so it only counts after one
        if had_capture and ob.changed is False and isinstance(ob.capture_change, (int, float)) and ob.capture_change > 0.02:
            ob.changed = True
        ob.mode_used = "vision"
    else:
        ob.frame = display_frame
    if want_apps:
        try:
            apps = client.call("apps", {}) or []
            if isinstance(apps, dict):
                apps = apps.get("apps") or []
            ob.apps = [one_line(a.get("name"), 100) for a in apps if isinstance(a, dict) and a.get("name")]
        except Exception:
            ob.apps = []
    ob.ms = (time.monotonic() - t0) * 1000
    return ob
