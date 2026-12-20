"""Turn the helper's view of the screen into a compact observation.

The candidate list is general: it is built from whatever the Accessibility tree
reports, with no knowledge of particular apps."""

import hashlib
import time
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
    return lab


def value_of(el: Dict[str, Any]) -> Optional[str]:
    if is_secure(el):
        return None
    v = el.get("value")
    if v is None or isinstance(v, (dict, list)):
        return None
    if isinstance(v, bool):
        return "on" if v else "off"
    s = str(v).replace("\n", "\u21b5")
    return s


def _clip(s: str, n: int = LABEL_MAX) -> str:
    s = " ".join(s.split())
    return s if len(s) <= n else s[: n - 1] + "\u2026"


class Candidate(object):
    __slots__ = ("idx", "id", "role", "subrole", "label", "value", "enabled", "focused",
                 "selected", "secure", "frame", "center", "actions", "long_value")

    def __init__(self, idx, el, label=None, long_value=False):
        self.idx = idx
        self.id = el.get("id")
        self.role = el.get("role") or "AXUnknown"
        self.subrole = el.get("subrole")
        self.label = label if label is not None else label_of(el)
        self.value = value_of(el)
        self.long_value = long_value
        self.enabled = el.get("enabled", True) is not False
        self.focused = bool(el.get("focused"))
        self.selected = bool(el.get("selected"))
        self.secure = is_secure(el)
        f = el.get("frame") or [0, 0, 0, 0]
        self.frame = [float(f[0]), float(f[1]), float(f[2]), float(f[3])]
        self.center = (self.frame[0] + self.frame[2] / 2.0, self.frame[1] + self.frame[3] / 2.0)
        self.actions = list(el.get("actions") or [])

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


def build_candidates(snapshot: Dict[str, Any], cap: int = 120) -> List[Candidate]:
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
    for order, el in enumerate(els):
        f = el.get("frame")
        if not f or len(f) < 4 or f[2] <= 0 or f[3] <= 0:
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
    uniq = uniq[:cap]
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
    return [Candidate(i + 1, el, label=label, long_value=(el is main_area))
            for i, (order, el, label) in enumerate(uniq)]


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


class Observation(object):
    def __init__(self):
        self.ts = time.time()
        self.app = {}            # type: Dict[str, Any]
        self.window = {}         # type: Dict[str, Any]
        self.snapshot_id = None
        self.candidates = []     # type: List[Candidate]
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
        self.labelled = 0
        self.no_window = False

    def focused(self) -> Optional[Candidate]:
        for c in self.candidates:
            if c.focused:
                return c
        return None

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
                places: Optional[List[str]] = None) -> str:
        lines = []
        lines.append("Frontmost app: %s" % (self.app.get("name") or "?"))
        if self.no_window:
            lines.append("Window: none. This app has no open window; use its menus or a shortcut.")
        else:
            where = self.window.get("document")
            lines.append("Window: %s%s" % (self.window.get("title") or "(untitled)",
                                           " (location: %s)" % where if where else ""))
        if places:
            lines.append("Places seen earlier in this task:")
            lines.extend("  " + p for p in places[-5:])
        if show_apps and self.apps:
            lines.append("Running apps: %s" % ", ".join(self.apps[:40]))
        if self.changed is not None:
            lines.append("Screen changed since last action: %s" % ("yes" if self.changed else "NO"))
        if recent:
            lines.append("Last actions:")
            lines.extend("  " + r for r in recent[-6:])
        if note:
            lines.append("Note: " + note)
        fr = self.frame if self.image_b64 else None
        lines.append("Elements (number role \"name\" =value flags%s):"
                     % (" @x,y in 0-1000 screenshot coords" if fr is not None else ""))
        for c in self.candidates:
            s = "%d %s" % (c.idx, short_role(c.role))
            if c.label:
                s += ' "%s"' % _clip(c.label, 110 if c.role in ROW_ROLES else LABEL_MAX)
            if c.value:
                s += " =%s" % _clip(c.value, LONG_VALUE_MAX if c.long_value else 60)
            flags = []
            if not c.enabled:
                flags.append("disabled")
            if c.focused:
                flags.append("focused")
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
        if not self.candidates:
            lines.append("  (no accessible elements; use the screenshot)" if self.image_b64
                         else "  (no accessible elements)")
        if self.truncated:
            lines.append("(list truncated)")
        return "\n".join(lines)


def signature_of(snapshot: Dict[str, Any]) -> str:
    h = hashlib.sha1()
    app = (snapshot.get("app") or {}).get("bundle_id") or (snapshot.get("app") or {}).get("name") or ""
    h.update(str(app).encode())
    h.update(str((snapshot.get("window") or {}).get("title")).encode())
    for el in snapshot.get("elements") or []:
        h.update(("%s|%s|%s|%s|%s|%s;" % (el.get("role"), el.get("title"), el.get("description"),
                                           "" if is_secure(el) else el.get("value"),
                                           el.get("focused"), el.get("enabled"))).encode("utf-8", "replace"))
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
    ob.app = snap.get("app") or {}
    ob.window = snap.get("window") or {}
    ob.truncated = bool(snap.get("truncated"))
    ob.candidates = build_candidates(snap, cap)
    ob.by_idx = {c.idx: c for c in ob.candidates}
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
            ob.apps = [a.get("name") for a in apps if isinstance(a, dict) and a.get("name")]
        except Exception:
            ob.apps = []
    ob.ms = (time.monotonic() - t0) * 1000
    return ob
