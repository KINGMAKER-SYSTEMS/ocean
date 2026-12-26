"""What a build of the daemon scores on the old faults, and whether a later build is worse.

`ocean_eval.py score` and `ocean_eval.py compare` run this. `compare` also reads two results
of `ocean-turn-replay`, which have the same format and say more about each request.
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
# What the replay counts of the requests of recorded chats.
COUNTS = {"rounds": "requests", "bytes": "bytes", "definitions": "of them tool definitions",
          "results": "of them tool results", "reused": "of them like the start of the request before",
          "not_called": "calls of tools that the build does not have"}


def play_all(runner, daemon, suite, folder):
    """Case -> its result. One that took too long is played once more, with nothing beside it.

    So a slow machine is told from a daemon that hangs.
    """
    end = time.monotonic() + SECONDS
    command = [sys.executable, "-IB", runner, "run", "--daemon", daemon, "--suite", suite]
    cases = play(command, [path.stem for path in suite.glob("*.json")], AT_ONCE, folder / "together", end)
    slow = [name for name, case in cases.items() if case["status"] == "timeout"]
    again = play(command, slow, 1, folder / "alone", end)
    for case in again.values():
        if case["status"] == "unfinished":
            case["error"] = "it took too long, and there was no time to play it again"
    cases.update(again)
    return dict(sorted(cases.items()))


def play(command, cases, at_once, folder, end):
    """Play each of `cases` in a run of its own, `at_once` at a time, until `end`."""
    folder.mkdir()
    waiting, running, results = sorted(cases, reverse=True), {}, {}
    try:
        while (waiting or running) and time.monotonic() < end:
            while waiting and len(running) < at_once:
                case = waiting.pop()
                running[case] = subprocess.Popen(
                    [*command, folder / case, "--only", case], stdout=subprocess.DEVNULL)
            for case in [case for case, child in running.items() if child.poll() is not None]:
                del running[case]
                results[case] = result_of(folder / case, case)
            time.sleep(0.05)
    finally:
        for child in running.values():
            child.terminate()
        for child in running.values():
            child.wait()
    for case in [*running, *waiting]:
        results[case] = {"status": "unfinished", "rounds": 0, "bytes": 0,
                         "error": f"the score ended after {SECONDS} seconds"}
    return results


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
        cases = play_all(runner, daemon, suite, Path(folder))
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
    what = "recorded chats play to their end" if "recordings" in score else "old faults stay away"
    return (f"{score['revision']}: {score['passed']} of {len(score['cases'])} {what}, "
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


def in_a_table(old, new):
    """The sums of the recorded chats and of the jobs that both builds played to their end."""
    lines = []
    for kind in ("chat", "job"):
        names = [name for name, case in old["cases"].items() if name.startswith(f"{kind}-")
                 and case["status"] == new["cases"].get(name, {}).get("status") == "passed"]
        if not names:
            continue
        lines += ["", f"| {len(names)} {kind}s | before | now | |", "|---|---:|---:|---:|"]
        for count, words in COUNTS.items():
            before, now = (sum(score["cases"][name][count] for name in names) for score in (old, new))
            change = f"{100 * (now - before) / before:+.1f}%" if before else ""
            lines.append(f"| {words} | {before:,} | {now:,} | {change} |")
    return "\n".join(lines[1:])


def compare(old, new, accepted):
    """What is worse in `new` and nobody wanted, and what cannot be compared, one sentence each."""
    if old.get("recordings") != new.get("recordings"):
        raise ValueError("the two are not about the same cases")
    accepted = [line for line in accepted if line["since"] == old["revision"]]

    def allowed(what, case, otherwise):
        return max([otherwise] + [line[what] for line in accepted
                                  if what in line and line.get("case", case) == case])

    worse, unknown = [], []
    for case, before in old["cases"].items():
        now = new["cases"].get(case, {"status": "gone", "error": "no case has this name"})
        if before["status"] not in ("passed", "unfinished"):
            continue
        if "unfinished" in (before["status"], now["status"]):
            why = next(at["error"] for at in (now, before) if at["status"] == "unfinished")
            unknown.append(f"{case} was not measured: {before['status']} before, now {now['status']} ({why})")
            continue
        if now["status"] != "passed":
            if not allowed("lost", case, False):
                worse.append(f"{case} passed before, now {now['status']}: {now['error']}")
            continue
        sizes = [(what, name, before[what], now[what]) for what, name in (("rounds", "requests"), ("bytes", "bytes"))]
        if "reused" in before:
            # A request that is as long as before can cost ten times as much.
            sizes.append(("bytes", "bytes that no cache can have",
                          before["bytes"] - before["reused"], now["bytes"] - now["reused"]))
        for what, name, was, takes in sizes:
            if takes * 100 > was * (100 + allowed(what, case, GROWTH)):
                worse.append(f"{case} takes {takes:,} {name}, before {was:,}.")
    return worse, unknown
