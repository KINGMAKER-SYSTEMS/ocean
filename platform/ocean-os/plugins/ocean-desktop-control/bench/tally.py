#!/usr/bin/env python3
"""What the raw results say: passes and runs per task, over every run in a results folder.

    python3 bench/tally.py <results folder> [--suite-file bench/tasks/hard.json] [--last 3]

Counts come from the results.jsonl each run wrote. A tally kept by hand in the notes had drifted (20 tasks
passed at least once where the files show 16), so quote this one. Runs the bench voided are left out and counted."""
import argparse
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent


def rows(folder):
    """Every result row under a folder, oldest first, one per run, task and repetition."""
    seen = {}
    for f in sorted(Path(folder).rglob("results.jsonl")):
        for line in f.read_text(errors="replace").splitlines():
            try:
                r = json.loads(line)
            except ValueError:
                continue
            if isinstance(r, dict) and r.get("task"):
                seen[(r.get("run_id"), r["task"], r.get("rep"))] = r
    return [seen[k] for k in sorted(seen, key=lambda k: tuple(str(x) for x in k))]


def tally(results, tasks, last=3):
    """{"tasks": {id: (passes, runs, passes in the last few, how many those are)}, "passes", "runs", "passed",
    "run", "of", "void"} for the given task ids."""
    void = [r for r in results if r.get("void") and r["task"] in tasks]
    out = {}
    for t in tasks:
        ok = [bool(r.get("success")) for r in results if r["task"] == t and not r.get("void")]
        out[t] = (sum(ok), len(ok), sum(ok[-last:]), len(ok[-last:]))
    return {"tasks": out, "passes": sum(v[0] for v in out.values()), "runs": sum(v[1] for v in out.values()),
            "passed": sum(1 for v in out.values() if v[0]), "run": sum(1 for v in out.values() if v[1]),
            "of": len(tasks), "void": len(void)}


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("results")
    ap.add_argument("--suite-file", default=str(HERE / "tasks" / "hard.json"))
    ap.add_argument("--last", type=int, default=3)
    a = ap.parse_args(argv)
    ids = [t["id"] for t in json.loads(Path(a.suite_file).read_text())["tasks"]]
    t = tally(rows(a.results), ids, max(1, a.last))
    for k, (p, n, lp, ln) in sorted(t["tasks"].items(), key=lambda kv: (-kv[1][1], kv[0])):
        print("%-36s %s" % (k, "%d of %d, last %d: %d" % (p, n, ln, lp) if n else "not run"))
    print("%d passes in %d runs. %d of %d tasks passed at least once, %d run. %d voided runs left out."
          % (t["passes"], t["runs"], t["passed"], t["of"], t["run"], t["void"]))
    return 0


if __name__ == "__main__":
    sys.exit(main())
