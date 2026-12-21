"""What a Save or Open panel is really pointing at.

A panel shows a folder's name and never its path, and it opens on the last
folder the app used. Two folders with one name (a project's "Reports" and last
month's) look the same in it. The planner then saves into the wrong one, sees
no file where it expected one, and saves again. Everything here is read from
the screen and the disk; nothing is sent."""

import os
import re
import time
from typing import Dict, List, Optional, Tuple

from .observe import Observation, ROW_ROLES

_LIST = re.compile(r"\b(list|column|icon|gallery) view\b", re.I)
_NAME_LABEL = re.compile(r"^\s*(save as|export as|name)\s*:?\s*$", re.I)


def panel_where(ob: Observation) -> Optional[str]:
    """The folder name the panel shows in its Where pop-up."""
    for c in ob.candidates:
        if c.role == "AXPopUpButton" and (c.label or "").strip().lower().startswith("where"):
            v = c.value if isinstance(c.value, str) else ""
            return v.strip() or None
    return None


def panel_name(ob: Observation) -> Optional[str]:
    """The file name typed in the panel: the field after "Save As:", else the field with the keyboard."""
    after = False
    for c in ob.candidates:
        if c.role == "AXStaticText" and _NAME_LABEL.match(str(c.value or c.label or "")):
            after = True
            continue
        if after and c.is_text and isinstance(c.value, str) and c.value.strip():
            return c.value.strip()
        if after and c.role != "AXTextField":
            after = False
    for c in ob.candidates:
        if c.is_text and c.focused and isinstance(c.value, str) and c.value.strip() and not c.secure:
            return c.value.strip()
    return None


def panel_rows(ob: Observation) -> Optional[List[str]]:
    """Names of the files the panel lists, or None when it shows no list (a small panel)."""
    out, seen_list = [], False
    for c in ob.candidates:
        if c.role in ("AXOutline", "AXBrowser", "AXTable", "AXList") and _LIST.search(c.label or ""):
            seen_list = True
            continue
        if not seen_list or c.role not in ROW_ROLES:
            continue
        cols = [x.strip() for x in (c.label or "").split(" | ")]
        if len(cols) < 3 or cols[0].lower() == "name" or not cols[0]:
            continue        # a header, or a side bar row
        out.append(cols[0])
    return out if seen_list else None


def known_dirs(places: Dict[str, str]) -> List[str]:
    out = []  # type: List[str]
    for p in list((places or {}).values()):
        if not isinstance(p, str) or not p.startswith("/"):
            continue
        d = p if os.path.isdir(p) else os.path.dirname(p)
        if d and os.path.isdir(d) and d not in out:
            out.append(d)
    return out


def _names(d: str) -> set:
    try:
        ents = [n for n in os.listdir(d) if not n.startswith(".")]
    except OSError:
        return set()
    return set(ents) | set(os.path.splitext(n)[0] for n in ents)


def mismatch(ob: Observation, places: Dict[str, str]) -> Optional[Tuple[str, str, str]]:
    """(name, the folder of that name this task knows, a file the panel lists that is not in it)
    when the panel is certainly showing a different folder with the same name. None when the
    names differ, when two known folders share the name, or when it cannot be told."""
    where = panel_where(ob)
    rows = panel_rows(ob)
    if not where or rows is None:
        return None
    same = [d for d in known_dirs(places) if os.path.basename(d.rstrip("/")) == where]
    if len(same) != 1:
        return None
    have = _names(same[0])
    odd = [r for r in rows[:40] if r not in have]
    if odd:
        return where, same[0], odd[0]
    if not rows and have:
        return where, same[0], ""
    return None


def elsewhere(ob: Observation, places: Dict[str, str]) -> Optional[Tuple[str, List[str]]]:
    """(the folder the panel is in, the folders this task has used) when the panel's is none of them:
    apps open a panel in the folder they used last, which has nothing to do with this task. None when
    it is one of them, or when there is nothing to compare."""
    where = panel_where(ob)
    known = [os.path.basename(d.rstrip("/")) for d in known_dirs(places)]
    known = [k for i, k in enumerate(known) if k and k not in known[:i]]
    if not where or not known or where in known:
        return None
    return where, known[:3]


def written(dirs: List[str], name: str, since: float, wait_s: float = 0.8) -> Optional[str]:
    """The file called `name` (with or without an extension) written at or after `since` in one of `dirs`."""
    stem = os.path.splitext(name)[0] if "." in name else name
    deadline = time.time() + wait_s
    while True:
        for d in dirs[:12]:
            try:
                for n in os.listdir(d):
                    if n == name or os.path.splitext(n)[0] in (name, stem):
                        p = os.path.join(d, n)
                        if os.path.getmtime(p) >= since - 2:
                            return p
            except OSError:
                continue
        if time.time() >= deadline:
            return None
        time.sleep(0.15)
