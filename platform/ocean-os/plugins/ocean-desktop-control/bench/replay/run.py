"""Replay recorded screens against a planner setting and score the next move.

    python3 -m bench.replay.run --cases DIR_OR_FILE --model-url URL --model NAME \\
        [--setting none --setting low ...] [--repeat N] [--out FILE | --out-dir DIR]

Nothing here touches the screen: each case is one model call with the
observation text the pilot saw, graded on the parsed commands. Requests go
strictly one at a time. The endpoint address is never written to the results
(they say "<model-url>")."""

import argparse
import hashlib
import json
import os
import statistics
import sys
import time
from typing import Any, Dict, List, Optional

from bench.replay.cases import CaseError, load_cases, system_prompt
from bench.replay.client import CallFailed, chat
from bench.replay.grade import check_rules, grade_reply

# name -> request settings. "variants" limits which case variants a setting runs.
SETTINGS = {
    "none":     {"reasoning_effort": "none", "max_tokens": 400, "prompt": "current"},
    "low":      {"reasoning_effort": "low", "max_tokens": 1500, "prompt": "current"},
    "medium":   {"reasoning_effort": "medium", "max_tokens": 1500, "prompt": "current"},
    # the prompt the last live run had: no "Mac know-how" block, no several-commands rule
    "baseline": {"reasoning_effort": "none", "max_tokens": 400, "prompt": "baseline",
                 "variants": ["no-memory"]},
}


def plan(cases, settings: List[str], repeat: int):
    jobs = []
    for s in settings:
        allowed = SETTINGS[s].get("variants")
        for c in cases:
            if allowed and c.variant not in allowed:
                continue
            for r in range(repeat):
                jobs.append((s, c, r))
    return jobs


def _median(xs):
    xs = [x for x in xs if x is not None]
    return round(statistics.median(xs), 1) if xs else None


def _max(xs):
    xs = [x for x in xs if x is not None]
    return round(max(xs), 1) if xs else None


def summarise(results: List[Dict[str, Any]]) -> Dict[str, Any]:
    ok = [r for r in results if not r.get("error")]

    def acc(rows):
        return {"n": len(rows), "correct": sum(1 for r in rows if r["correct"]),
                "accuracy": round(sum(1 for r in rows if r["correct"]) / len(rows), 3) if rows else None}

    toks = [((r.get("usage") or {}).get("completion_tokens")) for r in ok]
    return {"all": acc(ok), "easy": acc([r for r in ok if r["difficulty"] == "easy"]),
            "hard": acc([r for r in ok if r["difficulty"] == "hard"]),
            "no-memory": acc([r for r in ok if r["variant"] == "no-memory"]),
            "memory": acc([r for r in ok if r["variant"] == "memory"]),
            "errors": len(results) - len(ok),
            "command_ms_median": _median([r["command_ms"] for r in ok]),
            "command_ms_worst": _max([r["command_ms"] for r in ok]),
            "ttft_ms_median": _median([r["ttft_ms"] for r in ok]),
            "total_ms_median": _median([r["total_ms"] for r in ok]),
            "total_ms_worst": _max([r["total_ms"] for r in ok]),
            "completion_tokens_median": _median(toks)}


def _pct(a):
    return "-" if a["accuracy"] is None else "%d/%d %3.0f%%" % (a["correct"], a["n"], 100 * a["accuracy"])


def _s(ms):
    return "-" if ms is None else "%.2fs" % (ms / 1000.0)


def print_summary(by_setting: Dict[str, List[Dict[str, Any]]], out=None):
    w = (out or sys.stdout).write
    w("\nPer setting (time-to-command = until the first runnable command line had streamed)\n")
    w("%-9s %-12s %-12s %-12s %-12s %-12s %8s %8s %8s %6s %4s\n" % (
        "setting", "all", "easy", "hard", "no-memory", "memory", "cmd med", "cmd max",
        "tot med", "tokens", "err"))
    for s, rows in by_setting.items():
        m = summarise(rows)
        w("%-9s %-12s %-12s %-12s %-12s %-12s %8s %8s %8s %6s %4d\n" % (
            s, _pct(m["all"]), _pct(m["easy"]), _pct(m["hard"]), _pct(m["no-memory"]),
            _pct(m["memory"]), _s(m["command_ms_median"]), _s(m["command_ms_worst"]),
            _s(m["total_ms_median"]), m["completion_tokens_median"] or "-", m["errors"]))
    ids = []
    for rows in by_setting.values():
        for r in rows:
            if r["case"] not in ids:
                ids.append(r["case"])
    w("\nPer case (Y/n = correct, then time-to-command)\n")
    w("%-40s %-4s" % ("case", "diff") + "".join(" %-15s" % s for s in by_setting) + "\n")
    for cid in ids:
        diff = ""
        cells = []
        for s, rows in by_setting.items():
            mine = [r for r in rows if r["case"] == cid]
            if not mine:
                cells.append("")
                continue
            diff = mine[0]["difficulty"]
            marks = "".join("E" if r.get("error") else ("Y" if r["correct"] else "n") for r in mine)
            cells.append("%s %s" % (marks, _s(_median([r["command_ms"] for r in mine]))))
        w("%-40s %-4s" % (cid[:40], diff) + "".join(" %-15s" % c for c in cells) + "\n")


def run_one(args, setting: str, case, system: str) -> Dict[str, Any]:
    cfg = SETTINGS[setting]
    rec = {"case": case.id, "group": case.group, "variant": case.variant,
           "difficulty": case.difficulty, "setting": setting, "correct": False}
    try:
        r = chat(args.model_url, args.model, case.messages(system), cfg["max_tokens"],
                 cfg["reasoning_effort"], timeout_s=args.timeout)
    except CallFailed as e:
        rec.update({"error": "%s: %s" % (e.kind, e), "error_kind": e.kind, "command_ms": None,
                    "ttft_ms": None, "total_ms": None})
        return rec
    g = grade_reply(case, r["text"], r["raw_actions"])
    cmd_ms = r["command_ms"]
    if cmd_ms is None and g["n_commands"]:
        cmd_ms = r["total_ms"]    # parsed only at the end of the stream, as the pilot does
    rec.update({"correct": g["correct"], "reason": g["reason"], "matched": g["matched"],
                "forbidden": g["forbidden"], "commands": g["commands"],
                "n_commands": g["n_commands"], "ttft_ms": r["ttft_ms"],
                "ttft_content_ms": r["ttft_content_ms"], "command_ms": cmd_ms,
                "total_ms": r["total_ms"], "usage": r["usage"], "finish_reason": r["finish_reason"],
                "reply": r["text"], "reasoning_chars": len(r["reasoning"]),
                "reasoning": r["reasoning"][:4000]})
    return rec


def regrade(args, cases) -> int:
    """Grade stored replies again (rules changed, replies did not). The reply
    text is parsed the way the pilot parses a finished reply."""
    by_id = {c.id: c for c in cases}
    by_setting = {}  # type: Dict[str, List[Dict[str, Any]]]
    metas = {}
    for path in args.regrade:
        with open(path, encoding="utf-8") as fh:
            old = json.load(fh)
        for rec in old.get("results", []):
            c = by_id.get(rec["case"])
            if c is None or rec.get("error"):
                continue
            g = grade_reply(c, rec.get("reply") or "")
            changed = g["correct"] != rec.get("correct")
            rec = dict(rec, correct=g["correct"], reason=g["reason"], matched=g["matched"],
                       forbidden=g["forbidden"], commands=g["commands"], n_commands=g["n_commands"],
                       difficulty=c.difficulty, variant=c.variant, group=c.group)
            if changed:
                print("regraded %-8s %-40s -> %s" % (rec["setting"], c.id, g["reason"]))
            by_setting.setdefault(rec["setting"], []).append(rec)
            metas[rec["setting"]] = {k: v for k, v in old.items() if k not in ("results", "summary")}
    print_summary(by_setting)
    if args.out:
        _write(args.out, {"regraded": True, "summary": {s: summarise(r) for s, r in by_setting.items()},
                          "results": [r for rows in by_setting.values() for r in rows]})
    if args.out_dir:
        os.makedirs(args.out_dir, exist_ok=True)
        for s, rows in by_setting.items():
            _write(os.path.join(args.out_dir, "results-%s.json" % s),
                   dict(metas[s], setting=s, regraded=True, summary=summarise(rows), results=rows))
    return 0


def main(argv: Optional[List[str]] = None) -> int:
    ap = argparse.ArgumentParser(prog="python3 -m bench.replay.run", description=__doc__.split("\n\n")[0])
    ap.add_argument("--cases", action="append", required=True, help="case file or directory (repeatable)")
    ap.add_argument("--model-url", help="OpenAI-compatible base URL (never written to results)")
    ap.add_argument("--model", help="model name")
    ap.add_argument("--setting", action="append", choices=sorted(SETTINGS),
                    help="setting to run (repeatable; default: none)")
    ap.add_argument("--repeat", type=int, default=1)
    ap.add_argument("--only", action="append", help="run only case ids starting with this (repeatable)")
    ap.add_argument("--out", help="write all results to this JSON file")
    ap.add_argument("--out-dir", help="write results-<setting>.json per setting here")
    ap.add_argument("--max-requests", type=int, default=220, help="refuse to start above this many calls")
    ap.add_argument("--timeout", type=float, default=90.0, help="seconds per call")
    ap.add_argument("--stop-after-failures", type=int, default=3,
                    help="stop after this many failed calls in a row")
    ap.add_argument("--dry-run", action="store_true", help="check cases and print the plan; no calls")
    ap.add_argument("--regrade", action="append",
                    help="re-grade replies in an earlier results JSON against the current cases; "
                         "no calls (repeatable; with --out/--out-dir writes the re-graded results)")
    args = ap.parse_args(argv)

    try:
        cases = load_cases(args.cases)
    except (CaseError, OSError, ValueError) as e:
        print("cases: %s" % e, file=sys.stderr)
        return 2
    if args.only:
        cases = [c for c in cases if any(c.id.startswith(p) for p in args.only)]
    probs = [p for c in cases for p in check_rules(c)]
    if probs:
        print("case rules have problems:\n  " + "\n  ".join(probs), file=sys.stderr)
        return 2
    if args.regrade:
        return regrade(args, cases)
    settings = args.setting or ["none"]
    jobs = plan(cases, settings, max(1, args.repeat))
    easy = sum(1 for c in cases if c.difficulty == "easy")
    print("%d cases (%d easy, %d hard), %d groups; settings %s; %d requests" % (
        len(cases), easy, len(cases) - easy, len({c.group for c in cases}), ", ".join(settings), len(jobs)))
    if args.dry_run:
        return 0
    if not args.model_url or not args.model:
        print("--model-url and --model are required", file=sys.stderr)
        return 2
    if len(jobs) > args.max_requests:
        print("plan needs %d requests, over --max-requests %d" % (len(jobs), args.max_requests), file=sys.stderr)
        return 2

    from urllib.parse import urlsplit
    host = urlsplit(args.model_url if "://" in args.model_url else "http://" + args.model_url).hostname
    _SCRUB[:] = [x for x in (args.model_url.rstrip("/"), host) if x]
    systems = {s: system_prompt(SETTINGS[s]["prompt"]) for s in settings}
    by_setting = {s: [] for s in settings}  # type: Dict[str, List[Dict[str, Any]]]
    fails = 0
    sent = 0
    stopped = None
    for setting, case, rep in jobs:
        rec = run_one(args, setting, case, systems[setting])
        sent += 1
        rec["repeat"] = rep
        by_setting[setting].append(rec)
        print("[%3d/%d] %-8s %-40s %s %s %s" % (
            sent, len(jobs), setting, case.id[:40],
            "ERR" if rec.get("error") else ("ok  " if rec["correct"] else "MISS"),
            _s(rec.get("command_ms")), rec.get("error") or rec.get("reason", "")), flush=True)
        if rec.get("error"):
            fails += 1
            if fails >= args.stop_after_failures:
                stopped = "stopped after %d failed calls in a row (last: %s)" % (fails, rec["error"])
                print(stopped, file=sys.stderr)
                break
        else:
            fails = 0

    print_summary(by_setting)
    meta = {"model_url": "<model-url>", "model": args.model, "temperature": 0,
            "requests_sent": sent, "stopped": stopped, "repeat": args.repeat,
            "time": time.strftime("%Y-%m-%dT%H:%M:%S"),
            "settings": {s: dict(SETTINGS[s], system_sha=hashlib.sha256(systems[s].encode()).hexdigest()[:12])
                         for s in settings}}
    if args.out:
        _write(args.out, dict(meta, summary={s: summarise(r) for s, r in by_setting.items()},
                              results=[r for rows in by_setting.values() for r in rows]))
    if args.out_dir:
        os.makedirs(args.out_dir, exist_ok=True)
        for s, rows in by_setting.items():
            _write(os.path.join(args.out_dir, "results-%s.json" % s),
                   dict(meta, setting=s, summary=summarise(rows), results=rows))
    return 1 if stopped else 0


_SCRUB = []  # type: List[str]


def _write(path: str, obj: Dict[str, Any]):
    text = json.dumps(obj, indent=1, ensure_ascii=False)
    for s in _SCRUB:
        text = text.replace(s, "<model-url>")
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(text + "\n")


if __name__ == "__main__":
    sys.exit(main())
