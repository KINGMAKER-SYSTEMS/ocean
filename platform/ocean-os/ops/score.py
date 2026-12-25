"""What a build of the daemon scores on the old faults, and whether a later build is worse.

`ocean_eval.py score` and `ocean_eval.py compare` run this.
"""

import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import tomllib


FIXES = Path(__file__).resolve().with_name("eval-fixtures") / "fixes"
ACCEPTED = FIXES.with_name("accepted.toml")
AT_ONCE = 4
# The step of ci.yml that takes a score has two minutes, and is to end by itself.
SECONDS = 100
# How much more a case may take before it counts as worse, in percent.
GROWTH = 10


def play(runner, daemon, suite, folder):
    """Play each case of `suite` in a run of its own, a few at a time, and yield its result."""
    waiting = sorted((path.stem for path in suite.glob("*.json")), reverse=True)
    running, end = {}, time.monotonic() + SECONDS
    try:
        while (waiting or running) and time.monotonic() < end:
            while waiting and len(running) < AT_ONCE:
                case = waiting.pop()
                running[case] = subprocess.Popen(
                    [sys.executable, "-IB", runner, "run", folder / case, "--daemon", daemon,
                     "--suite", suite, "--only", case],
                    stdout=subprocess.DEVNULL,
                )
            for case in [case for case, child in running.items() if child.poll() is not None]:
                del running[case]
                yield case, result_of(folder / case, case)
            time.sleep(0.05)
    finally:
        for child in running.values():
            child.terminate()
        for child in running.values():
            child.wait()
    for case in [*running, *reversed(waiting)]:
        yield case, {"status": "unfinished", "rounds": 0, "bytes": 0,
                     "error": f"the score ended after {SECONDS} seconds"}


def result_of(run, case):
    results, requests = run / "results.json", run / case / "requests.jsonl"
    result = {"status": "error", "error": "the case did not run"}
    if results.exists():
        [result] = json.loads(results.read_text())["cases"]
    sizes = []
    if requests.exists():
        sizes = [json.loads(line)["bytes"] for line in requests.read_text().splitlines()]
    row = {"status": result["status"], "rounds": len(sizes), "bytes": sum(sizes)}
    if row["status"] != "passed":
        row["error"] = result.get("error") or f"its test ended with {result['test_exit_code']}"
    return row


def measure(runner, daemon, suite=FIXES):
    daemon = daemon.resolve(strict=True)
    version = subprocess.run([daemon, "--version"], check=True, capture_output=True, text=True, timeout=30)
    with daemon.open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as folder:
        cases = dict(sorted(play(runner, daemon, suite, Path(folder))))
    return {
        "schema": 1,
        "revision": version.stdout.split()[-1],
        "daemon_sha256": digest,
        "passed": sum(case["status"] == "passed" for case in cases.values()),
        "rounds": sum(case["rounds"] for case in cases.values()),
        "bytes": sum(case["bytes"] for case in cases.values()),
        "cases": cases,
    }


def in_words(score):
    return (f"{score['revision']}: {score['passed']} of {len(score['cases'])} old faults stay away, "
            f"{score['rounds']} requests, {score['bytes']:,} bytes")


def read_score(path):
    score = json.loads(path.read_text())
    if score.get("schema") != 1:
        raise ValueError(f"{path} is not a score")
    return score


def read_accepted():
    """The wanted changes for the worse: one field says what, the others where and why."""
    lines = tomllib.loads(ACCEPTED.read_text()).get("accepted", [])
    for line in lines:
        what = set(line) - {"since", "case", "reason"}
        if not (line.get("since") and line.get("reason")) or len(what) != 1 or not (
            what <= {"rounds", "bytes"} or line.get("lost") is True and "case" in line
        ):
            raise ValueError(f"{ACCEPTED.name}: a line needs since, reason and one of rounds, bytes "
                             f"or a case with lost = true, not {line}")
    return lines


def compare(old, new, accepted):
    """What is worse in `new` and nobody wanted, one sentence each."""
    accepted = [line for line in accepted if line["since"] == old["revision"]]

    def allowed(what, case, otherwise):
        return max([otherwise] + [line[what] for line in accepted
                                  if what in line and line.get("case", case) == case])

    worse = []
    for case, before in old["cases"].items():
        if before["status"] != "passed":
            continue
        now = new["cases"].get(case, {"status": "gone", "error": "no case has this name"})
        if now["status"] != "passed":
            if not allowed("lost", case, False):
                worse.append(f"{case} passed before, now {now['status']}: {now['error']}")
            continue
        for what, name in (("rounds", "requests"), ("bytes", "bytes")):
            if now[what] * 100 > before[what] * (100 + allowed(what, case, GROWTH)):
                worse.append(f"{case} takes {now[what]:,} {name}, before {before[what]:,}.")
    return worse
