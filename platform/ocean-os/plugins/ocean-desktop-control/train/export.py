"""Recorded pilot journals -> chat-format training examples (JSON lines).

    python3 -m train.export --journals <state>/tasks --results <bench results> --out <dir> [--heldout 0.2]

Two kinds of example:

  step    system prompt + goal + observation -> the reply that was sent,
          rebuilt from what ran ("say" line, then the command line). Only from
          tasks whose result was verified (a benchmark verdict, or the pilot's
          own on-disk confirmation of a save goal), and only replies that ran
          as sent: none that were invalid, dropped, failed, cut short, left the
          screen unchanged, or were sent again later (a retry).
  ground  "which element number is <role> "<name>"?" -> the number, from any
          observation: cheap practice at reading the element list.

Near-duplicates (same goal, same screen apart from clock times and run
stamps, same reply) are kept once. The held-out split is by task group (all
runs of the same request land on the same side), never by step.

Files written to --out (which must be outside the source tree):
  train.jsonl          step + ground examples for training
  valid.jsonl          held-out step + ground examples (mlx-lm reads this name)
  heldout-steps.jsonl  held-out step examples only, for train/eval.py
Every line is {"messages": [...], "meta": {...}} and, with --images, an
"images" list holding the screenshot the pilot kept for that look, if any.
Journals hold private screen contents: keep the output on this Mac.
"""

import argparse
import hashlib
import json
import os
import random
import re
import sys
from typing import Any, Dict, List, Optional, Tuple

if __package__ in (None, ""):
    sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from pilot import prompts                                      # noqa: E402
from pilot.notebook import (_norm_outcome, _refusal, _repo_root, bench_verdicts,  # noqa: E402
                            command_text, split_replies, words)

GROUND_SYSTEM = ("You read a numbered list of on-screen elements. Reply with the number of the element "
                 "asked for, and nothing else.")
ELEMENT_LINE = re.compile(r'^(\d+) ([a-z]+)(?: "([^"\n]{1,80})")?', re.M)
_STAMP = re.compile(r"\b\d{8}-\d{6}\b|\b\d{1,2}:\d{2}(?:\s?[AP]M)?\b|\u202f")


def _norm_obs(s: str) -> str:
    return re.sub(r"\s+", " ", _STAMP.sub("", s or "")).strip().lower()


def group_key(goal: str, task_id: str, by: str) -> str:
    return task_id if by == "task" else " ".join(sorted(words(goal))) or task_id


def is_heldout(key: str, frac: float, seed: int) -> bool:
    if frac <= 0:
        return False
    h = int(hashlib.sha256(("%d|%s" % (seed, key)).encode("utf-8")).hexdigest()[:8], 16)
    return (h % 10000) / 10000.0 < frac


def _targets(line: str) -> List[int]:
    out = []
    for cmd in line.split(" ; "):
        m = re.match(r"^(?:press|click|dclick|rclick|type|select|scroll) (\d+)\b", cmd)
        if m:
            out.append(int(m.group(1)))
    return out


def reply_text(rp) -> Optional[str]:
    """The reply that was sent, rebuilt; None when it cannot be exact."""
    if rp.instant:
        return rp.instant
    cmds = []
    for c in rp.cmds:
        t = command_text(c.action)
        if t is None:
            return None
        cmds.append(t)
    if not cmds and rp.done and rp.done[0]:
        cmds.append(command_text({"do": "done", "summary": rp.done[1]}))
    if not cmds and rp.ask:
        cmds.append(command_text({"do": "ask", "question": rp.ask}))
    if not cmds:
        return None
    if rp.n_actions is not None and rp.n_actions != len(cmds):
        return None       # something in it was not journaled as a step (a wait): not exact
    line = " ; ".join(cmds)
    say = re.sub(r"\s+", " ", rp.say or "").strip()
    return (say + "\n" + line) if say else line


def task_examples(rows: List[Dict[str, Any]], outcome: Any, state_dir: Optional[str], images: bool
                  ) -> Tuple[List[Dict[str, Any]], List[Dict[str, Any]], Dict[str, int], str, str]:
    """(step examples, ground examples, drop counts, goal, task id) of one journal."""
    drops = {}  # type: Dict[str, int]

    def drop(why):
        drops[why] = drops.get(why, 0) + 1

    goal, tid, system, goal_msg = "", "", prompts.SYSTEM, None
    for r in rows:
        if r.get("kind") == "task_start":
            goal = r.get("goal") or goal
        elif r.get("kind") == "goal_update" and r.get("goal"):
            goal = r["goal"]
        elif r.get("kind") == "prompt_prefix" and goal_msg is None:
            system = r.get("system") or system
            goal_msg = r.get("goal")
        elif r.get("kind") == "event" and r.get("task_id"):
            tid = tid or r["task_id"]
    goal_msg = goal_msg or prompts.goal_message(goal, [], "")
    reps = split_replies(rows)
    grounds = []  # type: List[Dict[str, Any]]
    steps = []    # type: List[Dict[str, Any]]
    if _refusal(rows, goal):
        drops["task refused (secret or secure field)"] = len(reps)
        return [], [], drops, goal, tid
    for rp in reps:
        if rp.observation:
            grounds.append({"obs": rp.observation, "app": rp.app, "frame": rp.frame})
    oc = _norm_outcome(outcome, rows)
    if not (oc["verified"] and oc["success"]):
        drops["task not verified successful"] = len(reps)
        return [], grounds, drops, goal, tid
    texts = []
    for rp in reps:
        texts.append(reply_text(rp) if rp.observation else None)
    for i, rp in enumerate(reps):
        if not rp.observation:
            continue
        if rp.invalid:
            drop("invalid reply")
            continue
        if rp.dropped or rp.interrupted:
            drop("dropped or interrupted")
            continue
        if rp.failed:
            drop("a command failed")
            continue
        if rp.changed_after is False:
            drop("screen did not change")
            continue
        t = texts[i]
        if t is None:
            drop("reply not rebuildable")
            continue
        line = t.split("\n")[-1]
        if line in [(x or "").split("\n")[-1] for x in texts[i + 1:]]:
            drop("retried later")
            continue
        if any(not re.search(r"^%d " % n, rp.observation, re.M) for n in _targets(line)):
            drop("target outside the journaled observation")
            continue
        ex = {"messages": [{"role": "system", "content": system},
                           {"role": "user", "content": goal_msg},
                           {"role": "user", "content": rp.observation},
                           {"role": "assistant", "content": t}],
              "meta": {"kind": "step", "task": tid, "app": rp.app, "verified_by": oc["by"]}}
        _attach_image(ex, rp.frame, state_dir, images)
        steps.append(ex)
    return steps, grounds, drops, goal, tid


def _attach_image(ex, frame, state_dir, images):
    if images and frame and state_dir:
        p = os.path.join(state_dir, frame)
        if os.path.isfile(p):
            ex["images"] = [os.path.abspath(p)]


def ground_examples(obs: str, app: Optional[str], rng: random.Random, per_obs: int) -> List[Dict[str, Any]]:
    seen = {}  # type: Dict[Tuple[str, str], List[int]]
    for m in ELEMENT_LINE.finditer(obs or ""):
        if m.group(3):
            seen.setdefault((m.group(2), m.group(3)), []).append(int(m.group(1)))
    unique = [(k, v[0]) for k, v in seen.items() if len(v) == 1]
    rng.shuffle(unique)
    out = []
    for (role, name), n in unique[:per_obs]:
        q = 'Which element number is the %s "%s"? Reply with the number only.' % (role, name)
        out.append({"messages": [{"role": "system", "content": GROUND_SYSTEM},
                                 {"role": "user", "content": obs + "\n\n" + q},
                                 {"role": "assistant", "content": str(n)}],
                    "meta": {"kind": "ground", "app": app}})
    return out


def _key(ex: Dict[str, Any], goal: str) -> str:
    m = ex["messages"]
    return hashlib.sha256(json.dumps([goal.lower().strip(), _norm_obs(m[-2]["content"]), m[-1]["content"]],
                                     ensure_ascii=False).encode("utf-8")).hexdigest()


def export(journal_dirs: List[str], out_dir: str, results: Optional[str] = None, heldout: float = 0.0,
           group_by: str = "goal", seed: int = 7, per_obs: int = 2, images: bool = False) -> Dict[str, Any]:
    real = os.path.realpath(out_dir)
    repo = _repo_root()
    if repo and (real == repo or real.startswith(repo + os.sep)):
        raise SystemExit("--out must be outside the source tree")
    os.makedirs(real, mode=0o700, exist_ok=True)
    verdicts = bench_verdicts(results) if results else {}
    rng = random.Random(seed)
    files = {"train": [], "valid": [], "heldout-steps": []}  # type: Dict[str, List[Dict[str, Any]]]
    seen = set()
    stats = {"tasks": 0, "tasks_verified_ok": 0, "steps": {"train": 0, "heldout": 0},
             "ground": {"train": 0, "heldout": 0}, "by_app": {}, "dropped": {}, "near_duplicates": 0}
    for jd in journal_dirs:
        state_dir = os.path.dirname(os.path.abspath(jd))
        for name in sorted(os.listdir(jd)):
            if not re.match(r"^\d{8}-\d{6}-[0-9a-f]{6}\.jsonl$", name):
                continue
            tid = name[:-6]
            rows = []
            with open(os.path.join(jd, name), "r", encoding="utf-8") as fh:
                for line in fh:
                    try:
                        rows.append(json.loads(line))
                    except ValueError:
                        continue
            stats["tasks"] += 1
            steps, grounds, drops, goal, _ = task_examples(rows, verdicts.get(tid), state_dir, images)
            for k, v in drops.items():
                stats["dropped"][k] = stats["dropped"].get(k, 0) + v
            if steps:
                stats["tasks_verified_ok"] += 1
            held = is_heldout(group_key(goal, tid, group_by), heldout, seed)
            side = "heldout" if held else "train"
            for ex in steps:
                k = _key(ex, goal)
                if k in seen:
                    stats["near_duplicates"] += 1
                    continue
                seen.add(k)
                ex["meta"]["group"] = group_key(goal, tid, group_by)[:120]
                (files["valid"] if held else files["train"]).append(ex)
                if held:
                    files["heldout-steps"].append(ex)
                stats["steps"][side] += 1
                app = ex["meta"].get("app") or "?"
                stats["by_app"].setdefault(app, {"steps": 0, "ground": 0})["steps"] += 1
            for g in grounds:
                for ex in ground_examples(g["obs"], g["app"], rng, per_obs):
                    k = _key(ex, "")
                    if k in seen:
                        stats["near_duplicates"] += 1
                        continue
                    seen.add(k)
                    _attach_image(ex, g["frame"], state_dir, images)
                    (files["valid"] if held else files["train"]).append(ex)
                    stats["ground"][side] += 1
                    app = g["app"] or "?"
                    stats["by_app"].setdefault(app, {"steps": 0, "ground": 0})["ground"] += 1
    for fname, exs in files.items():
        path = os.path.join(real, fname + ".jsonl")
        fd = os.open(path + ".tmp", os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            for ex in exs:
                fh.write(json.dumps(ex, ensure_ascii=False) + "\n")
        os.replace(path + ".tmp", path)
    return stats


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--journals", action="append", required=True, help="a pilot state/tasks folder (repeatable)")
    ap.add_argument("--results", help="benchmark results folder (results/*/runs/*.json) for verdicts")
    ap.add_argument("--out", required=True, help="output folder, outside the source tree")
    ap.add_argument("--heldout", type=float, default=0.0, help="fraction of task groups held out (0..1)")
    ap.add_argument("--group-by", choices=("goal", "task"), default="goal",
                    help="held-out unit: all runs of the same request (goal, default) or each task run")
    ap.add_argument("--seed", type=int, default=7)
    ap.add_argument("--ground-per-look", type=int, default=2, help="grounding examples per observation")
    ap.add_argument("--images", action="store_true", help="add the kept screenshot path, when there is one")
    a = ap.parse_args(argv)
    stats = export(a.journals, a.out, a.results, a.heldout, a.group_by, a.seed, a.ground_per_look, a.images)
    print("tasks read: %d, verified successful with usable steps: %d" % (stats["tasks"], stats["tasks_verified_ok"]))
    print("step examples: %d train, %d held out" % (stats["steps"]["train"], stats["steps"]["heldout"]))
    print("grounding examples: %d train, %d held out" % (stats["ground"]["train"], stats["ground"]["heldout"]))
    print("near-duplicates dropped: %d" % stats["near_duplicates"])
    for app, c in sorted(stats["by_app"].items()):
        print("  %-24s steps %4d  ground %4d" % (app, c["steps"], c["ground"]))
    for why, n in sorted(stats["dropped"].items(), key=lambda kv: -kv[1]):
        print("  dropped (%s): %d" % (why, n))
    return stats


if __name__ == "__main__":
    main()
