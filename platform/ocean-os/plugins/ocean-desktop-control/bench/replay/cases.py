"""Replay cases: loading, the element list read back out of an observation,
the memory lines the current pilot adds, and the prompt the pilot would send.

A case is one decision point: a goal, the observation text the planner saw,
and a grading rule (see grade.py). Format in README.md."""

import json
import os
import re
from typing import Any, Dict, List, Optional

from pilot import prompts

DIFFICULTIES = ("easy", "hard")


class CaseError(Exception):
    pass


# ---------------------------------------------------------------------------
# the element list, read back from Observation.to_text output
# ---------------------------------------------------------------------------

_EL_HEAD = re.compile(r"^\[?(\d+)\]?\s+(\S+)(.*)$")
_AT = re.compile(r"\s+@(-?\d+),(-?\d+)$")
_FLAGS = re.compile(r"\s+\(((?:disabled|focused|selected|secure)(?:,(?:disabled|focused|selected|secure))*)\)$")


def parse_element_line(line: str) -> Optional[Dict[str, Any]]:
    """One line of the numbered element list -> {idx, role, name, value, flags, at}.
    Returns None for anything that is not an element line."""
    m = _EL_HEAD.match(line.strip())
    if not m:
        return None
    idx, role, rest = int(m.group(1)), m.group(2), m.group(3)
    at = None
    am = _AT.search(rest)
    if am:
        at = (int(am.group(1)), int(am.group(2)))
        rest = rest[:am.start()]
    flags = []  # type: List[str]
    fm = _FLAGS.search(rest)
    if fm:
        flags = fm.group(1).split(",")
        rest = rest[:fm.start()]
    rest = rest.strip()
    name, value = "", None
    if rest.startswith('"'):
        end = rest.find('" =', 1)
        if end < 0:
            end = rest.rfind('"')
        if end <= 0:
            return None
        name = rest[1:end]
        rest = rest[end + 1:].strip()
    if rest.startswith("="):
        value = rest[1:]
    elif rest:
        return None
    return {"idx": idx, "role": role.lower(), "name": name, "value": value,
            "flags": flags, "at": at}


def parse_elements(obs_text: str) -> List[Dict[str, Any]]:
    """Every element listed after the "Elements" header line."""
    out = []  # type: List[Dict[str, Any]]
    started = False
    for line in obs_text.splitlines():
        if not started:
            if line.startswith("Elements"):
                started = True
            continue
        el = parse_element_line(line)
        if el is not None:
            out.append(el)
    return out


# ---------------------------------------------------------------------------
# memory lines, printed the way Observation.to_text prints them
# ---------------------------------------------------------------------------

def add_memory(obs_text: str, location: Optional[str] = None,
               places: Optional[List[str]] = None,
               header_lines: Optional[List[str]] = None) -> str:
    """Add " (location: X)" to the Window line and a "Places seen earlier in
    this task:" block (plus any extra header lines) right after it, which is
    where the current pilot prints them. A text with no Window line gets the
    block after its first line."""
    lines = obs_text.split("\n")
    at = next((i for i, l in enumerate(lines) if l.startswith("Window: ")), None)
    if at is None:
        at = 0
    elif location and "(location: " not in lines[at]:
        lines[at] = lines[at] + " (location: %s)" % location
    extra = []  # type: List[str]
    if places:
        extra.append("Places seen earlier in this task:")
        extra.extend("  " + p for p in places[-5:])
    extra.extend(header_lines or [])
    return "\n".join(lines[:at + 1] + extra + lines[at + 1:])


# ---------------------------------------------------------------------------
# system prompt variants
# ---------------------------------------------------------------------------

def system_without_know_how(system: str) -> str:
    """The system prompt as it was before the "Mac know-how" block and the
    several-commands rule were added: drop that block (up to the next blank
    line) and any example reply that uses cmd+shift+g."""
    paras = system.split("\n\n")
    keep = [p for p in paras if not p.lstrip().startswith("Mac know-how:")
            and "cmd+shift+g" not in p and "goto " not in p.split("\n", 1)[-1]]
    return "\n\n".join(keep)


def system_prompt(kind: str) -> str:
    if kind == "current":
        return prompts.SYSTEM
    if kind == "baseline":
        return system_without_know_how(prompts.SYSTEM)
    raise CaseError("unknown prompt kind %r" % kind)


# ---------------------------------------------------------------------------
# loading
# ---------------------------------------------------------------------------

class Case(object):
    __slots__ = ("id", "group", "variant", "difficulty", "goal", "corrections", "context",
                 "observation", "accept", "forbid", "note", "source")

    def __init__(self, d: Dict[str, Any], base_dir: str = ".", source: str = ""):
        self.source = source
        try:
            self.id = str(d["id"])
            self.goal = str(d["goal"])
        except KeyError as e:
            raise CaseError("%s: case is missing %s" % (source, e))
        self.group = str(d.get("group") or self.id)
        self.variant = str(d.get("variant") or "no-memory")
        self.difficulty = str(d.get("difficulty") or "")
        if self.difficulty not in DIFFICULTIES:
            raise CaseError("%s: difficulty must be easy or hard" % self.id)
        self.corrections = list(d.get("corrections") or [])
        self.context = d.get("context") or None
        obs = d.get("observation")
        if obs is None and d.get("observation_file"):
            path = os.path.join(base_dir, d["observation_file"])
            with open(path, encoding="utf-8") as fh:
                obs = fh.read()
        if not isinstance(obs, str) or not obs.strip():
            raise CaseError("%s: needs observation text" % self.id)
        if d.get("location") or d.get("places") or d.get("header_lines"):
            obs = add_memory(obs, d.get("location"), d.get("places"), d.get("header_lines"))
        self.observation = obs.rstrip("\n")
        self.accept = d.get("accept") or []
        self.forbid = d.get("forbid") or []
        if not isinstance(self.accept, list) or not self.accept:
            raise CaseError("%s: needs at least one accept rule" % self.id)
        if not isinstance(self.forbid, list):
            raise CaseError("%s: forbid must be a list" % self.id)
        self.note = str(d.get("note") or "")

    @property
    def elements(self) -> List[Dict[str, Any]]:
        return parse_elements(self.observation)

    def messages(self, system: str) -> List[Dict[str, Any]]:
        """What the pilot sends for this step (text only)."""
        return [{"role": "system", "content": system},
                {"role": "user", "content": prompts.goal_message(self.goal, self.corrections,
                                                                  self.context)},
                {"role": "user", "content": self.observation}]


def _case_dicts(obj: Any) -> List[Dict[str, Any]]:
    if isinstance(obj, dict) and isinstance(obj.get("cases"), list):
        return obj["cases"]
    if isinstance(obj, list):
        return obj
    if isinstance(obj, dict):
        return [obj]
    raise CaseError("a case file holds a case, a list of cases or {\"cases\": [...]}")


def load_cases(paths: List[str]) -> List[Case]:
    """Cases from files and directories (every *.json in a directory, sorted).
    Ids must be unique."""
    files = []  # type: List[str]
    for p in paths:
        if os.path.isdir(p):
            files.extend(os.path.join(p, f) for f in sorted(os.listdir(p)) if f.endswith(".json"))
        else:
            files.append(p)
    out = []  # type: List[Case]
    seen = set()
    for f in files:
        with open(f, encoding="utf-8") as fh:
            obj = json.load(fh)
        for d in _case_dicts(obj):
            c = Case(d, os.path.dirname(os.path.abspath(f)), os.path.basename(f))
            if c.id in seen:
                raise CaseError("duplicate case id %r" % c.id)
            seen.add(c.id)
            out.append(c)
    return out
