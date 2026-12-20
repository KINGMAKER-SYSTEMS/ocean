"""Menu commands by name.

The planner names a command (`menu "File > Compress"`); the pilot finds the
real item in the app's menu bar (the helper's `menus` listing), rates it by
its real title, and has the helper press exactly that item. Everything here
is pure: lists in, a path or a reason out."""
import re
from typing import Any, Dict, List, Optional, Tuple

_SPLIT = re.compile(r"\s*(?:>|\u2192|\u25b8|\u203a)\s*")


def split_path(text: str) -> List[str]:
    """["File", "Compress"] for "File > Compress" (also the arrow characters
    menus are written with)."""
    return [p.strip() for p in _SPLIT.split(text or "") if p.strip()]


def _norm(s: str) -> str:
    s = re.sub(r"\s+", " ", (s or "").strip()).casefold()
    return re.sub(r"\s*(?:\u2026|\.\.\.)$", "", s)


def match(want: str, titles: List[str], last: bool) -> Tuple[Optional[int], List[str]]:
    """(index, []) for the one title `want` names, else (None, the titles that
    tied; empty when none did). Exact, then ignoring case and a trailing
    ellipsis, then (the last element only) a title that starts with `want`
    and a space: Finder shows `Compress "Logs"`."""
    tiers = [[i for i, t in enumerate(titles) if t == want],
             [i for i, t in enumerate(titles) if _norm(t) == _norm(want)]]
    if last:
        w = _norm(want) + " "
        tiers.append([i for i, t in enumerate(titles) if _norm(t).startswith(w)])
    for hits in tiers:
        if len(hits) == 1:
            return hits[0], []
        if len(hits) > 1:
            return None, [titles[i] for i in hits]
    return None, []


def _items(xs) -> List[Dict[str, Any]]:
    """Items as shown: without the option-key alternates the helper marks
    (Finder lists `Compress` twice and `Eject` three times)."""
    return [x for x in (xs or []) if isinstance(x, dict) and not x.get("alternate")]


def _leaves(menus: List[Dict[str, Any]]):
    """Every pressable item as (path, item)."""
    for m in menus:
        for it in _items(m.get("items")):
            if it.get("submenu"):
                for sub in _items(it["submenu"]):
                    yield [m.get("title") or "", it.get("title") or "", sub.get("title") or ""], sub
            else:
                yield [m.get("title") or "", it.get("title") or ""], it


def _anywhere(menus: List[Dict[str, Any]], want: str, within: Optional[str] = None):
    """The one item called `want` anywhere in the menu bar (or under the
    top-level menu `within`)."""
    leaves = [(p, it) for p, it in _leaves(menus) if within is None or p[0] == within]
    idx, tied = match(want, [p[-1] for p, _ in leaves], True)
    if idx is not None:
        return leaves[idx], []
    tied_paths = [" > ".join(p) for p, _ in leaves if p[-1] in tied]
    return None, tied_paths


def resolve(menus: List[Dict[str, Any]], path: List[str]) -> Dict[str, Any]:
    """{"path": real titles, "enabled", "shortcut"} or {"error": not_found |
    ambiguous, "candidates": [...], "at": the part that failed}.

    Forgiving about where an item lives, never about which item: the item
    alone ("Compress"), an item named under the menu that holds its submenu
    ("Edit > Find and Replace…"), or under the wrong menu, all resolve when
    exactly one item has that name."""
    path = [p for p in path if p]
    if not path:
        return {"error": "not_found", "at": "", "candidates": [m.get("title") or "" for m in menus]}

    def ok(p, it):
        return {"path": p, "enabled": bool(it.get("enabled", True)), "shortcut": it.get("shortcut")}

    def fallback(at, cands):
        hit, tied = _anywhere(menus, path[-1])
        if hit is not None:
            return ok(*hit)
        if tied:
            return {"error": "ambiguous", "at": path[-1], "candidates": tied[:30]}
        return {"error": "not_found", "at": at, "candidates": cands[:40]}

    if len(path) == 1:
        return fallback(path[0], [m.get("title") or "" for m in menus])
    tops = [m.get("title") or "" for m in menus]
    mi, tied = match(path[0], tops, False)
    if mi is None:
        return fallback(path[0], tied or tops)
    menu = menus[mi]
    items = _items(menu.get("items"))
    titles = [it.get("title") or "" for it in items]
    if len(path) == 2:
        ii, tied = match(path[1], titles, True)
        if ii is not None and not items[ii].get("submenu"):
            return ok([tops[mi], titles[ii]], items[ii])
        if ii is not None:      # a submenu was named, not a command
            return {"error": "not_found", "at": path[1],
                    "candidates": ["%s > %s" % (titles[ii], s.get("title") or "")
                                   for s in _items(items[ii]["submenu"])][:40]}
        if tied:
            return {"error": "ambiguous", "at": path[1], "candidates": tied[:30]}
        hit, tied2 = _anywhere(menus, path[1], within=tops[mi])     # in one of this menu's submenus
        if hit is not None:
            return ok(*hit)
        if tied2:
            return {"error": "ambiguous", "at": path[1], "candidates": tied2[:30]}
        return fallback(path[1], titles)
    ii, tied = match(path[1], titles, False)
    if ii is None or not items[ii].get("submenu"):
        return fallback(path[1], tied or titles)
    subs = _items(items[ii]["submenu"])
    stitles = [s.get("title") or "" for s in subs]
    si, tied = match(path[2], stitles, True)
    if si is None:
        if tied:
            return {"error": "ambiguous", "at": path[2], "candidates": tied[:30]}
        return fallback(path[2], stitles)
    return ok([tops[mi], titles[ii], stitles[si]], subs[si])


def top_titles(menus: List[Dict[str, Any]]) -> List[str]:
    """Menu names for the planner's view: not the Apple menu, not Help."""
    return [t for t in (m.get("title") or "" for m in menus) if t and t not in ("Apple", "Help")][:14]
