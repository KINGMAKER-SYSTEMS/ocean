"""Grading a reply against a case's rules, in terms of parsed commands.

The reply goes through the pilot's own parser (pilot.actions.parse_reply, or
the actions the stream scanner already found) and validator, against an
Observation rebuilt from the case's element list, so a number that is not on
screen is caught the way the pilot catches it. Element numbers are then
resolved to the element's role, name and value, and the rules match on those.

A rule is either one condition (a dict) or {"steps": [cond, ...]}: the
reply's commands, from the first, must match the steps in order. A step with
"optional": true is only checked when the reply has a command in that place.
Commands after the last step are free. "label" names a rule in the results.

A condition holds any of:
  do             command kind or list: press click double_click right_click type
                 key scroll drag open activate wait done ask ("dclick", "rclick" ok)
  index          element number or list; null in the list also allows no element
                 (e.g. type at the keyboard focus)
  to_index       drag destination element number or list
  name           element name equals (or list of names); case and spacing ignored
  name_contains  element name contains (string or list: all must appear)
  role           element role or list ("button", "row", "textfield", ...)
  value_contains element value contains
  combo          key combo or list (normalised like the pilot: "Cmd+Shift+G" ok)
  text_contains / text_not_contains / text_endswith / text_equals
                 on the typed text (case ignored; a trailing "/" is ignored for endswith)
  app_contains   open/activate argument contains
  any_of         list of conditions, one must match
A forbid entry is a condition; if ANY executed command matches one, the reply
is a miss even when an accept rule matched."""

import re
from typing import Any, Dict, List, Optional, Tuple

from pilot import actions as pa
from pilot.observe import Candidate, Observation

try:
    from pilot.config import Config
    MAX_BATCH = Config().max_batch
except Exception:  # pragma: no cover - config shape changed
    MAX_BATCH = 5

_DO_WORDS = dict(pa._CMD_WORDS)
_DO_WORDS.update(pa.ALIASES)
_DO_WORDS.update({k: k for k in pa.KINDS})


def norm_do(word: str) -> str:
    w = str(word).strip().lower()
    return _DO_WORDS.get(w, w)


def _norm(s: Any) -> str:
    return " ".join(str(s or "").split()).lower()


def _as_list(v: Any) -> List[Any]:
    return list(v) if isinstance(v, (list, tuple)) else [v]


# ---------------------------------------------------------------------------
# reply -> resolved commands
# ---------------------------------------------------------------------------

def observation_from_elements(elements: List[Dict[str, Any]]) -> Observation:
    ob = Observation()
    for el in elements:
        c = Candidate(el["idx"], {"role": el["role"]}, label=el.get("name") or "")
        c.value = el.get("value")
        c.focused = "focused" in (el.get("flags") or [])
        c.selected = "selected" in (el.get("flags") or [])
        c.enabled = "disabled" not in (el.get("flags") or [])
        ob.candidates.append(c)
        ob.by_idx[c.idx] = c
    return ob


def _element_at(elements: List[Dict[str, Any]], pt: Tuple[float, float]) -> Optional[Dict[str, Any]]:
    """The listed element nearest a 0-1000 point, when the list carries
    positions and one is within 15 units."""
    best, best_d = None, None
    for el in elements:
        if not el.get("at"):
            continue
        d = abs(el["at"][0] - pt[0]) + abs(el["at"][1] - pt[1])
        if d <= 15 and (best_d is None or d < best_d):
            best, best_d = el, d
    return best


def resolve(raw_actions: List[Dict[str, Any]], elements: List[Dict[str, Any]],
            max_batch: int = MAX_BATCH) -> Tuple[List[Dict[str, Any]], Optional[str]]:
    """Validate raw action dicts like the pilot and resolve their targets.
    Returns (commands, error): the commands up to the first invalid one (the
    pilot would not get past it) and that one's error, if any."""
    ob = observation_from_elements(elements)
    by_idx = {el["idx"]: el for el in elements}
    out = []  # type: List[Dict[str, Any]]
    for raw in raw_actions[:max_batch]:
        try:
            a = pa.validate(raw, ob)
        except pa.InvalidAction as e:
            return out, str(e)
        el = None
        if a.target is not None:
            el = by_idx.get(a.target)
        elif a.point is not None:
            el = _element_at(elements, a.point)
        cmd = {"do": a.do, "target": a.target, "point": list(a.point) if a.point else None,
               "role": el["role"] if el else None, "name": el["name"] if el else None,
               "value": el.get("value") if el else None, "text": a.text, "combo": a.combo,
               "app": a.app, "risk": a.risk, "to": a.to, "describe": a.describe(ob)}
        out.append(cmd)
    return out, None


def parse(reply_text: str) -> Tuple[List[Dict[str, Any]], Optional[str]]:
    """Raw action dicts from a whole reply via the pilot parser."""
    try:
        _, acts = pa.parse_reply(reply_text)
    except pa.InvalidAction as e:
        return [], str(e)
    return acts, None


# ---------------------------------------------------------------------------
# matching
# ---------------------------------------------------------------------------

def cond_match(cond: Dict[str, Any], cmd: Dict[str, Any]) -> bool:
    if "any_of" in cond:
        if not any(cond_match(c, cmd) for c in cond["any_of"]):
            return False
    if "do" in cond and cmd["do"] not in [norm_do(d) for d in _as_list(cond["do"])]:
        return False
    if "index" in cond and cmd.get("target") not in [None if i is None else int(i)
                                                      for i in _as_list(cond["index"])]:
        return False
    if "to_index" in cond and cmd.get("to") not in [int(i) for i in _as_list(cond["to_index"])]:
        return False
    name = _norm(cmd.get("name"))
    if "name" in cond:
        if cmd.get("name") is None or name not in [_norm(n) for n in _as_list(cond["name"])]:
            return False
    if "name_contains" in cond:
        if cmd.get("name") is None or not all(_norm(n) in name for n in _as_list(cond["name_contains"])):
            return False
    if "role" in cond and _norm(cmd.get("role")) not in [_norm(r) for r in _as_list(cond["role"])]:
        return False
    if "value_contains" in cond:
        v = _norm(cmd.get("value"))
        if not all(_norm(x) in v for x in _as_list(cond["value_contains"])):
            return False
    if "combo" in cond:
        if cmd.get("combo") is None:
            return False
        if cmd["combo"] not in [pa.normalise_combo(c) for c in _as_list(cond["combo"])]:
            return False
    text = cmd.get("text")
    tl = (text or "").lower()
    if "text_contains" in cond:
        if text is None or not all(str(x).lower() in tl for x in _as_list(cond["text_contains"])):
            return False
    if "text_not_contains" in cond:
        if any(str(x).lower() in tl for x in _as_list(cond["text_not_contains"])):
            return False
    if "text_endswith" in cond:
        t = tl.strip().rstrip("/")
        if text is None or not any(t.endswith(str(x).lower().rstrip("/")) for x in _as_list(cond["text_endswith"])):
            return False
    if "text_equals" in cond:
        if text is None or tl.strip() not in [str(x).lower() for x in _as_list(cond["text_equals"])]:
            return False
    if "app_contains" in cond:
        app = (cmd.get("app") or "").lower()
        if not any(str(x).lower() in app for x in _as_list(cond["app_contains"])):
            return False
    return True


def rule_steps(rule: Dict[str, Any]) -> List[Dict[str, Any]]:
    return rule["steps"] if isinstance(rule.get("steps"), list) else [rule]


def rule_match(rule: Dict[str, Any], cmds: List[Dict[str, Any]]) -> bool:
    steps = rule_steps(rule)
    for i, step in enumerate(steps):
        if i >= len(cmds):
            return all(s.get("optional") for s in steps[i:])
        if not cond_match(step, cmds[i]):
            return False
    return True


def rule_label(rule: Dict[str, Any], i: int) -> str:
    return str(rule.get("label") or "rule %d" % (i + 1))


def grade_commands(case, cmds: List[Dict[str, Any]], error: Optional[str] = None) -> Dict[str, Any]:
    """Verdict for resolved commands. `error` is a parse or validation error."""
    out = {"correct": False, "matched": None, "forbidden": None, "reason": "",
           "commands": [c["describe"] for c in cmds], "n_commands": len(cmds)}
    if not cmds:
        out["reason"] = "no runnable command" + (": %s" % error if error else "")
        return out
    for cmd in cmds:
        for j, f in enumerate(case.forbid):
            if cond_match(f, cmd):
                out["forbidden"] = rule_label(f, j)
                out["reason"] = "forbidden: %s (%s)" % (cmd["describe"], out["forbidden"])
                return out
    for i, rule in enumerate(case.accept):
        if rule_match(rule, cmds):
            out["correct"] = True
            out["matched"] = rule_label(rule, i)
            out["reason"] = "ok: " + out["matched"]
            return out
    out["reason"] = "no accept rule matched" + (" (stopped at invalid command: %s)" % error if error else "")
    return out


def grade_reply(case, reply_text: str, raw_actions: Optional[List[Dict[str, Any]]] = None) -> Dict[str, Any]:
    """Grade a reply. `raw_actions` are the actions the stream scanner handed
    over (what the pilot executes); without them the whole text is parsed."""
    perr = None
    if raw_actions is None:
        raw_actions, perr = parse(reply_text)
    cmds, verr = resolve(raw_actions, case.elements)
    return grade_commands(case, cmds, verr or perr)


_RULE_KEYS = frozenset(["do", "index", "to_index", "name", "name_contains", "role", "value_contains", "combo",
                        "text_contains", "text_not_contains", "text_endswith", "text_equals",
                        "app_contains", "any_of", "optional", "label", "steps"])


def check_rules(case) -> List[str]:
    """Problems with a case's rules: unknown keys, indexes not on screen,
    names that no element has."""
    probs = []  # type: List[str]
    els = case.elements
    idxs = {e["idx"] for e in els}
    names = {_norm(e["name"]) for e in els}

    def walk(cond, where):
        for k in cond:
            if k not in _RULE_KEYS:
                probs.append("%s: %s: unknown key %r" % (case.id, where, k))
        for i in _as_list(cond.get("index", [])) + _as_list(cond.get("to_index", [])):
            if i is not None and int(i) not in idxs:
                probs.append("%s: %s: index %s not in the element list" % (case.id, where, i))
        for n in _as_list(cond.get("name", [])):
            if _norm(n) not in names:
                probs.append("%s: %s: no element named %r" % (case.id, where, n))
        if "do" in cond:
            for d in _as_list(cond["do"]):
                if norm_do(d) not in pa.KINDS:
                    probs.append("%s: %s: unknown command %r" % (case.id, where, d))
        for c in cond.get("any_of", []):
            walk(c, where + "/any_of")
        for s in cond.get("steps", []) if isinstance(cond.get("steps"), list) else []:
            walk(s, where + "/step")

    for i, r in enumerate(case.accept):
        walk(r, "accept %d" % (i + 1))
    for i, r in enumerate(case.forbid):
        walk(r, "forbid %d" % (i + 1))
    return probs
