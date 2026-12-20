"""What this Mac's own help books say about a goal, chosen by the planner.

Matching a goal's words against help titles finds "Morph drum beats in
Alchemy" for "make a beat". The planner, asked how the app's guide would
title the articles it needs, writes "Set tempo" and "Bounce a project to an
audio file", and those find the right topics. So the model writes the
titles, the help books find candidates for each, the model picks which to
read, and the steps of those are what the planner is shown.

Two short model calls (about half a second each on the planner measured),
made once per app per task, off the loop's thread. Everything here is an aid:
any failure returns None and the task goes on without a guide.
"""

import re
from typing import Any, Callable, List, Optional, Tuple

TITLES = ("You help someone look things up in a Mac app's user guide. Given what they want done and the app in front, write "
          "the titles of the help articles they should read, as that guide would word them: one per line, at most four, each "
          "a short task phrase such as \"Combine PDFs\" or \"Rename files and folders\". One line for each distinct thing they "
          "will have to do that they might not know how to do. No numbering, no other words.")

PICK = ("Someone wants something done on a Mac. Below are numbered help articles from the Mac's own user guides. Reply with "
        "the numbers of the articles whose steps they need, most useful first, at most three, separated by spaces. Leave out "
        "any that is about something else. If none fits, reply: none. No other words.")

MAX_TITLES, PER_TITLE, MAX_CANDIDATES, MAX_PICKED = 4, 3, 10, 3

_LEAD = re.compile(r"^[\s\-\*\u2022\d\.\)\"'`]+")
_NUM = re.compile(r"\d+")


def _line(x: Any, limit: int) -> str:
    return " ".join(str(x or "").split())[:limit]


def titles(ask: Callable[[str, str, int], str], goal: str, app: str) -> List[str]:
    """The help-article titles the planner would look for, at most four."""
    text = ask(TITLES, "App in front: %s\nWhat they want: %s" % (_line(app, 60), _line(goal, 700)), 80)
    out = []  # type: List[str]
    for ln in (text or "").splitlines():
        t = _line(_LEAD.sub("", ln).rstrip("\"'`. "), 80)
        if len(t) >= 4 and t.casefold() not in (x.casefold() for x in out):
            out.append(t)
    return out[:MAX_TITLES]


def candidates(hb: Any, phrases: List[str], bundle_id: Optional[str], app_name: Optional[str]) -> List[Any]:
    """Topics the books offer for those titles: the best few of each, taken
    in turn so every title is represented before any gets its second."""
    per = []
    for q in phrases:
        try:
            per.append(list(hb.search(q, bundle_id=bundle_id, app_name=app_name, k=PER_TITLE)))
        except Exception:
            per.append([])
    out, seen = [], set()
    for rank in range(PER_TITLE):
        for hits in per:
            if rank < len(hits):
                t = hits[rank]
                key = (getattr(t, "book", None), getattr(t, "id", None))
                if key not in seen and len(out) < MAX_CANDIDATES:
                    seen.add(key)
                    out.append(t)
    return out


def pick(ask: Callable[[str, str, int], str], goal: str, app: str, topics: List[Any]) -> List[Any]:
    """The topics the planner would read, in its order; [] when it says none
    fit or its reply names no listed number."""
    if not topics:
        return []
    listing = "\n".join("%d. %s%s" % (i + 1, _line(t.title, 110),
                                      (" - " + _line(t.summary, 110)) if getattr(t, "summary", "") else "")
                        for i, t in enumerate(topics))
    text = ask(PICK, "App in front: %s\nWhat they want: %s\n\nArticles:\n%s" % (_line(app, 60), _line(goal, 700), listing), 20)
    out = []  # type: List[Any]
    for m in _NUM.findall(text or ""):
        i = int(m) - 1
        if 0 <= i < len(topics) and topics[i] not in out:
            out.append(topics[i])
    return out[:MAX_PICKED]


def build(hb: Any, ask: Callable[[str, str, int], str], goal: str, bundle_id: Optional[str],
          app_name: Optional[str], max_chars: int = 2100) -> Tuple[Optional[str], List[str], List[str]]:
    """(guide text or None, the titles asked for, the topics read)."""
    try:
        phrases = titles(ask, goal, app_name or "")
    except Exception:
        phrases = []
    if not phrases:
        return None, [], []
    try:
        chosen = pick(ask, goal, app_name or "", candidates(hb, phrases, bundle_id, app_name))
    except Exception:
        chosen = []
    if not chosen:
        return None, phrases, []
    each = max(300, max_chars // len(chosen) - 80)
    parts, read = [], []
    for t in chosen:
        try:
            body = hb.steps(t, max_chars=each)
        except Exception:
            body = None
        if body:
            head = _line(t.title, 120)
            lines = [x for x in body.splitlines() if _line(x, 200).casefold() != head.casefold()]
            parts.append("## %s\n%s" % (head, "\n".join(lines)))
            read.append(_line(t.title, 120))
    return ("\n".join(parts) or None), phrases, read
