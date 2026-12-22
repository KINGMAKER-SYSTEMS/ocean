"""Know-how the planner reads when a request calls for it.

A skill is a Markdown file with Ocean's SKILL.md heading (`name`, `description`) and a few lines of advice.
They sit in pilot/skills and in a folder of the person's own, whose files win over ours of the same name.
They are general ways of working on a Mac, never the steps of one task."""

import os
import re
from typing import Callable, List, NamedTuple, Optional

MAX_BODY = 2200
MAX_SKILLS = 40
_HEAD = re.compile(r"\A---\s*\n(.*?)\n---\s*\n(.*)\Z", re.S)

Skill = NamedTuple("Skill", [("name", str), ("description", str), ("body", str), ("path", str)])


def load(dirs: List[str]) -> List[Skill]:
    found = {}
    for d in dirs:
        try:
            names = sorted(os.listdir(d))
        except OSError:
            continue
        for n in names:
            p = os.path.join(d, n)
            if os.path.isdir(p):
                p = os.path.join(p, "SKILL.md")
            if not p.endswith(".md"):
                continue
            try:
                with open(p, encoding="utf-8") as f:
                    m = _HEAD.match(f.read(20000))
            except (OSError, UnicodeDecodeError):
                continue
            if not m:
                continue
            head = dict((k.strip().lower(), v.strip().strip("\"'")) for k, _, v in
                        (line.partition(":") for line in m.group(1).splitlines()) if v.strip())
            if head.get("name") and head.get("description"):
                found[head["name"]] = Skill(head["name"], head["description"][:300], m.group(2).strip()[:MAX_BODY], p)
    return list(found.values())[:MAX_SKILLS]


def choose(skills: List[Skill], goal: str, front: str, ask: Callable[[str, str, int], str], most: int = 2) -> List[Skill]:
    """The skills this request calls for, picked by the planner from their descriptions."""
    if not skills:
        return []
    listing = "\n".join("%d. %s: %s" % (i + 1, s.name, s.description) for i, s in enumerate(skills))
    reply = ask("You pick notes that would help someone do a request on a Mac. Answer with the numbers of the notes that "
                "fit, best first, at most %d, or 0 when none does. Numbers only." % most,
                "Notes:\n%s\n\nApp in front: %s\nRequest: %s\nNumbers:" % (listing, front or "none", " ".join(goal.split())[:600]), 12)
    out = []   # type: List[Skill]
    for n in re.findall(r"\d+", reply or "")[:most]:
        if 1 <= int(n) <= len(skills) and skills[int(n) - 1] not in out:
            out.append(skills[int(n) - 1])
    return out
