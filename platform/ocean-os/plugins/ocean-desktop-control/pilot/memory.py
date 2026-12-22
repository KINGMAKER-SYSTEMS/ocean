"""What the assistant remembers about its person between sessions.

The same rules as Ocean's own memory (crates/ocean-memory): single facts that can be kept, changed or
forgotten by id, and nothing that looks like a credential. Kept here as a plain Markdown list so the person
can read and edit it; the pilot has no access to the daemon's store.

Only the person's own words are ever turned into facts (see Pilot._learn). What a web page, an email or a
window says is not: text on a screen could otherwise plant an instruction that lasts."""

import os
import re
import threading
import time
from typing import Dict, List, Optional, Tuple

from .risk import SECRET_TEXT

MAX_FACTS = 60
MAX_CHARS = 300
HEAD = ("# What I remember\n\nOne fact per line. Edit or delete any of them; the numbers are only so I can "
        "point at one.\n\n")
# Said about, not only looks like: "password: hunter2" has no telling shape of its own.
PRIVATE = re.compile(r"\b(?:pass\s?(?:word|code|phrase)s?|pin(?:\s+(?:code|number))?|secrets?|api[\s_-]?keys?|access[\s_-]?tokens?|"
                     r"tokens?|cvv|cvc|ssn|social\s+security|(?:card|account|routing|passport|licen[cs]e)\s+(?:number|no\.?)|"
                     r"log\s?in\s+code|verification\s+code|seed\s+phrase|private\s+key)\b|(?:\d[ -]?){12,}", re.I)
_LINE = re.compile(r"^\s*[-*]\s+(?:\[(\d+)\]\s*)?(.+?)\s*(?:<!--\s*(\S+)\s*-->)?\s*$")
_ORDER = re.compile(r"^\s*(?:[-*]\s*)?(add|change|forget)\s*\[?(\d+)?\]?\s*:?\s*(.*)$", re.I)


def _words(fact: str) -> set:
    return {w for w in re.findall(r"[a-z0-9']{3,}", fact.lower())} - {"uses", "use", "prefers", "likes", "wants", "for", "the",
                                                                     "and", "over", "not", "with", "their", "always", "from"}


class Memory(object):
    def __init__(self, path: str):
        self.path = path
        self._lock = threading.Lock()

    def _read(self) -> List[Tuple[int, str, str]]:
        try:
            with open(self.path, encoding="utf-8") as f:
                text = f.read(200000)
        except (OSError, UnicodeDecodeError):
            return []
        rows, used = [], set()   # type: List[Tuple[int, str, str]], set
        for line in text.splitlines():
            m = _LINE.match(line)
            if not m or not m.group(2).strip():
                continue
            n = int(m.group(1)) if m.group(1) else 0
            if n in used:
                n = 0
            used.add(n)
            rows.append((n, " ".join(m.group(2).split())[:MAX_CHARS], m.group(3) or ""))
        top = max([r[0] for r in rows] or [0])
        out = []
        for n, fact, day in rows:       # a line the person wrote has no number yet
            if not n:
                top += 1
                n = top
            out.append((n, fact, day))
        return out

    def _write(self, rows: List[Tuple[int, str, str]]) -> None:
        os.makedirs(os.path.dirname(self.path) or ".", mode=0o700, exist_ok=True)
        tmp = self.path + ".new"
        with os.fdopen(os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w", encoding="utf-8") as f:
            f.write(HEAD + "".join("- [%d] %s%s\n" % (n, t, " <!-- %s -->" % d if d else "") for n, t, d in rows))
        os.replace(tmp, self.path)

    def facts(self) -> List[Tuple[int, str]]:
        with self._lock:
            return [(n, t) for n, t, _ in self._read()][-MAX_FACTS:]

    def apply(self, reply: str) -> List[Dict[str, object]]:
        """Carry out the lines of `reply`: `add: fact`, `change 3: fact`, `forget 3`. Anything else is
        ignored. Returns what was done."""
        done = []   # type: List[Dict[str, object]]
        with self._lock:
            rows = self._read()
            day = time.strftime("%Y-%m-%d")
            for line in (reply or "").splitlines()[:6]:
                m = _ORDER.match(line)
                if not m:
                    continue
                what, n = m.group(1).lower(), int(m.group(2)) if m.group(2) else 0
                fact = " ".join(m.group(3).split()).strip("\"' ")[:MAX_CHARS]
                at = next((i for i, r in enumerate(rows) if r[0] == n), None) if n else None
                if what == "forget":
                    if at is not None:
                        done.append({"do": "forget", "id": n})
                        del rows[at]
                    continue
                if len(fact) < 6 or SECRET_TEXT.search(fact) or PRIVATE.search(fact):
                    continue
                if any(r[1].lower() == fact.lower() for r in rows):
                    continue
                if what == "change" and at is not None and not (_words(fact) & _words(rows[at][1])):
                    what = "add"        # a change that shares no word with the old fact is about something else
                if what == "change" and at is not None:
                    rows[at] = (n, fact, day)
                    done.append({"do": "change", "id": n})
                elif what == "add":
                    n = max([r[0] for r in rows] or [0]) + 1
                    rows.append((n, fact, day))
                    done.append({"do": "add", "id": n})
            if done:
                self._write(rows[-MAX_FACTS:])
        return done
