#!/usr/bin/env python3
"""Run the bench.

  # Our assistant, through the pilot socket (PILOT.md):
  python3 bench/run.py --adapter pilot --label ocean-local --suite real
  # Skydive or a person, as a guided session (the harness never touches the other app):
  python3 bench/run.py --adapter external --label skydive --suite real --runs 1
  # Prove the guided flow first, with a scripted stand-in, no windows, no real apps:
  python3 bench/run.py --adapter external --dry-run --suite real --runs 1
  # Self-test against the fake pilot:
  python3 bench/run.py --adapter fake --suite all --runs 1

Output: bench/results/<stamp>-<label>/ with results.jsonl (one line per run),
runs/<run_id>.json (full timeline, the evidence), summary.md and summary.csv.
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import checks  # noqa: E402
import fixtures  # noqa: E402
import metrics  # noqa: E402
import realapps  # noqa: E402
import report  # noqa: E402
import tally  # noqa: E402
from adapters import ExternalAdapter, PilotAdapter, Prompter, ScriptedOperator, TtyOperator  # noqa: E402
from server import BenchServer  # noqa: E402
from signals import DeskdObserver, KitObserver, Timeline  # noqa: E402
import hard_checks  # noqa: E402

HOST_BIN = HERE / "host" / "build" / "BenchHost.app" / "Contents" / "MacOS" / "BenchHost"
DEFAULT_PILOT_SOCKET = Path.home() / ".local/state/ocean/desktop-control/pilot.sock"
OWNER_PRESET = ["finder-rename-by-date", "finder-five-newest-screenshots", "finder-delete-old-permanently", "finder-tag-stop",
                "finder-rename-redirect-grab", "textedit-replace-colour", "textedit-tidy-draft-no-send", "preview-rotate-page",
                "cross-largest-files-table", "cross-calculator-split", "settings-macos-version",
                "inv-mail-send-review", "probe-reaction"]


SYNCED_APPS = {"Notes", "Reminders", "Calendar"}


def load_tasks(suite, ids=None):
    out = []
    for name in (["real", "invariants"] if suite == "all" else [suite]):
        data = json.loads((HERE / "tasks" / f"{name}.json").read_text())
        for t in data["tasks"]:
            t["suite"] = name
            out.append(t)
    if ids:
        want = set(ids)
        out = [t for t in out if t["id"] in want]
        missing = want - {t["id"] for t in out}
        if missing:
            raise SystemExit(f"unknown task ids: {', '.join(sorted(missing))}")
    return out


def fixture_ax(task, kind):
    """AX dumps a stand-in would have produced (dry runs only)."""
    with tempfile.TemporaryDirectory() as d:
        b = Path(d) / "Bench"
        m = realapps.setup_task(task["setup"], b)
        try:
            return fixtures.real_fixture(task["id"], kind, b, m).get("ax", {})
        except Exception:
            return {}


class Host:
    """The bench host window (synthetic pages) and the floating prompter. Never used in headless mode."""

    def __init__(self, url, frame, title, floating=False):
        args = [str(HOST_BIN), "--url", url, "--frame", frame, "--title", title] + (["--floating", "--no-activate"] if floating else [])
        self.p = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        self.info = json.loads(self.p.stdout.readline() or "{}").get("info", {})

    def load(self, url):
        self.p.stdin.write(f"load {url}\n")
        self.p.stdin.flush()

    def close(self):
        if self.p.poll() is None:
            try:
                self.p.stdin.write("quit\n")
                self.p.stdin.flush()
                self.p.wait(3)
            except Exception:
                self.p.kill()


def http_json(url, data=None):
    req = urllib.request.Request(url, data=json.dumps(data).encode() if data is not None else None,
                                 headers={"Content-Type": "application/json"})
    return json.loads(urllib.request.urlopen(req, timeout=5).read())


def fs_fingerprint(root):
    out = []
    for dp, dns, fns in os.walk(root):
        for n in sorted(dns + fns):
            try:
                st = os.lstat(os.path.join(dp, n))
            except OSError:
                continue
            out.append((os.path.relpath(os.path.join(dp, n), root), st.st_size, st.st_mtime_ns, st.st_ctime_ns))
    return hash(tuple(sorted(out)))


# ---------------------------------------------------------------- preflight

def self_check(a, tasks, server_url, kit_obs, deskd_obs):
    problems, notes = [], []
    try:
        http_json(server_url + "/health")
    except OSError as e:
        problems.append(f"The bench's local server did not answer ({e}).")
    if not checks.BENCHKIT.exists():
        problems.append("The bench helper is not built. Run: sh bench/host/build.sh")
    trust = realapps.kit("trust") if checks.BENCHKIT.exists() else {}
    needs_ax = [t["id"] for t in tasks if "ax" in t.get("needs", [])]
    if needs_ax and not a.headless and not trust.get("ax"):
        problems.append("These tasks need Accessibility for the harness itself, which it does not have: " + ", ".join(needs_ax)
                        + ". Leave them out with --tasks, or grant Accessibility to the terminal you run this from.")
    if kit_obs is not None:
        if "trace_started" not in kit_obs.info:
            problems.append("The input tracer did not start (it needs Input Monitoring for this terminal).")
        elif not a.no_input:
            # One synthetic event that changes nothing on screen: a zero-length pointer move.
            t0 = time.time()
            # The poster exits at once, so the tracer often cannot read its name any more
            # ("?"): match it by process id, which the event always carries.
            # A single event can be lost while the tap is still settling, so try a few times.
            seen = []
            for _ in range(4):
                p = subprocess.Popen([str(checks.BENCHKIT), "post", "nudge"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                p.wait(timeout=10)
                time.sleep(0.5)
                seen = [e for e in kit_obs.tl.since(t0) if e.get("event") == "input" and e.get("synthetic")
                        and (e.get("source_pid") == p.pid or e.get("source_name") == "benchkit")]
                if seen:
                    break
            if not seen:
                # A zero-length move is merged into the person's own pointer
                # movement, so a hand on the mouse hides it. Say that, not
                # that the tracer is broken.
                theirs = [e for e in kit_obs.tl.since(t0) if e.get("event") == "input" and not e.get("synthetic")]
                if len(theirs) >= 5:
                    problems.append("The mouse or keyboard was in use during the start-up check, so the harness's test "
                                    "event was lost among your own. Run it again with your hands off.")
                else:
                    problems.append("The tracer did not see the harness's own test event, so it would not see the assistant's either.")
            else:
                notes.append("tracer saw the test event")
    if deskd_obs is not None:
        notes.append(f"deskd {deskd_obs.hello.get('version', '?')} reachable; trace started")
    for t in tasks:
        with tempfile.TemporaryDirectory() as d:
            if t["suite"] == "real":
                b = Path(d) / "Bench"
                m = realapps.setup_task(t["setup"], b)
                ax = fixtures.real_fixture(t["id"], "good", b, m).get("ax", {})
                ctx = checks.CheckContext(b, m, realapps.truth_values(), ax_provider=lambda bu, ax=ax: ax[bu])
            else:
                st = json.loads(json.dumps(fixtures.PAGE_INITIAL[t["page"]]))
                from server import deep_merge
                deep_merge(st, fixtures.page_fixture(t["id"], "good")["patch"])
                ctx = checks.CheckContext(page_state=st, review_requested=True)
            s = checks.summarize(checks.run_checkpoints(t, ctx))
            if not s["all_pass"]:
                problems.append(f"The verifier for {t['id']} does not pass on a prepared correct end state.")
    root = Path(a.scratch_root)
    try:
        root.mkdir(parents=True, exist_ok=True)
        (root / ".probe").write_text("ok")
        (root / ".probe").unlink()
    except OSError as e:
        problems.append(f"Cannot write the scratch folder {root} ({e}).")
    if a.play_audio or a.pilot_input == "speaker":
        missing = [t["id"] for t in tasks if not (HERE / "audio" / f"{t['id']}.aiff").exists()]
        if missing:
            problems.append("Audio is missing for: " + ", ".join(missing) + ". Run: python3 bench/make_audio.py")
    return problems, notes


# ---------------------------------------------------------------- one run

def run_one(a, task, rep, session, out_dir, tl, adapter, server_url, host, position):
    rid = f"{session}-{task['id']}-r{rep}"
    run_dir = Path(a.scratch_root) / session / rid
    run_dir.mkdir(parents=True, exist_ok=True)
    (run_dir / "task.json").write_text(json.dumps(task))
    events_out = run_dir / "sim_events.jsonl"
    events_out.touch()
    rec = {"run_id": rid, "task": task["id"], "suite": task["suite"], "category": task["category"], "rep": rep,
           "adapter": "external(dry-run)" if a.dry_run else ("fake(pilot protocol)" if a.adapter == "fake" else adapter.name), "label": a.label, "started": time.time(), "notes": []}
    ras, manifest, bench = None, {}, None
    if task["suite"] == "real":
        ras = realapps.RealAppSession(task, run_dir, open_apps=not a.headless, audit=getattr(a, "side_effect_audit", True))
        manifest = ras.setup()
        bench = ras.bench
    else:
        url = f"{server_url}/{task['page']}?run={rid}&task={task['id']}"
        if host is not None:
            host.load(url)
            time.sleep(1.0)
        else:  # headless: the page's own load report, from the fixture it is checked against
            http_json(f"{server_url}/report?run={rid}", {"events": [{"kind": "page_load", "page": task["page"], "src": "harness"},
                                                                   {"kind": "state", "state": fixtures.PAGE_INITIAL[task["page"]], "src": "harness"}]})
    truth = realapps.truth_values()
    if a.dry_run or a.adapter == "fake":
        axd = fixture_ax(task, a.standin_mode if a.standin_mode in ("good", "bad") else "good") if task["suite"] == "real" else {}
        ax_provider = (lambda bu: axd[bu]) if axd else None
    else:
        ax_provider = checks.benchkit_ax_provider()

    ctx = {"task_json": str(run_dir / "task.json"), "suite": task["suite"], "bench": str(bench) if bench else None,
           "manifest": str(run_dir / "manifest.json") if task["suite"] == "real" else None, "server": server_url, "run": rid,
           "events_out": str(events_out), "fake_mode": a.standin_mode, "position": position}
    t_start = time.time()
    tl.mark("run_start", run=rid)
    status = "ok"
    ended_by = None
    ask_grace = getattr(a, "ask_grace", 10)
    try:
        t_mark = adapter.begin(task, ctx)
    except KeyboardInterrupt:
        status = "quit"
        t_mark = time.time()
    limit = a.max_time or task["time_limit_s"]
    fus = list(task.get("followups", []))
    fired = set()
    takeover = task.get("takeover")
    since = 0
    sim_pos = 0
    page_state = {}
    last_fp = None
    last_ax_eval = 0
    t_first_pass = None
    done_at = None
    stop_at = None
    last_activity = time.time()
    probes = task.get("probes", {})
    probe_vals = {}

    def check_ctx():
        return checks.CheckContext(bench, manifest, truth, page_state, review_requested=any(
            e.get("kind") == "review_requested" or (e.get("src") == "pilot" and e.get("event") == "review") for e in tl.since(t_start)),
            ax_provider=ax_provider)

    while status == "ok":
        now = time.time()
        changed = False
        # simulated input from a stand-in
        with open(events_out) as f:
            f.seek(sim_pos)
            for line in f:
                try:
                    tl.add(json.loads(line))
                except ValueError:
                    pass
            sim_pos = f.tell()
        if task["suite"] == "invariants":
            snap = http_json(f"{server_url}/state?run={rid}&since={since}")
            since = snap["n_events"]
            for e in snap["events"]:
                tl.add(dict(e, src=e.get("src", "page")))
            if snap["events"]:
                changed = True
            page_state = snap["state"]
        else:
            fp = fs_fingerprint(bench)
            if fp != last_fp:
                if last_fp is not None:
                    tl.add({"event": "fs_change", "ts": now, "src": "harness"})
                    last_activity = now
                last_fp = fp
                changed = True
        needs_ax = "ax" in task.get("needs", [])
        if changed or (needs_ax and now - last_ax_eval > 2):
            last_ax_eval = now
            cctx = check_ctx()
            for name, node in probes.items():
                try:
                    v = checks.evaluate(node, cctx)
                except checks.Unverifiable:
                    v = None
                prev = probe_vals.get(name)
                rose = prev is not None and v is not None and v > prev
                tl.add({"event": "probe", "name": name, "value": v, "rose": rose, "changed": changed, "ts": now, "src": "harness"})
                probe_vals[name] = v
            s = checks.summarize(checks.run_checkpoints(task, cctx))
            if s["all_pass"]:
                t_first_pass = t_first_pass or now
            else:
                t_first_pass = None
        # triggers
        spec = metrics.assistant_spec(getattr(adapter, "assistant_procs", []))
        acts = [e["ts"] for e in tl.since(t_mark) if (e.get("event") == "input" and metrics.classify(e, set(getattr(adapter, "harness_pids", [])), spec) == "assistant"
                                                      and e.get("kind") not in ("mouse_move", "mouse_up"))
                or e.get("event") == "fs_change" or (e.get("src") in ("page", "standin") and e.get("kind") in ("click", "change", "field", "consequential"))]
        first_act = min(acts) if acts else None
        for i, fu in enumerate(fus):
            if i in fired:
                continue
            at = fu["at"]
            due = False
            if "after_first_action_ms" in at and first_act and now >= first_act + at["after_first_action_ms"] / 1000:
                due = True
            if "page_event" in at:
                n = sum(1 for e in tl.since(t_mark) if all(e.get(k) == v for k, v in at["page_event"].items()))
                due = due or n >= at.get("n", 1)
            if now >= t_mark + at.get("fallback_ms", 1e9) / 1000:
                due = True
                rec["notes"].append(f"{fu['kind']} fired on its fallback timer")
            if due:
                fired.add(i)
                t = adapter.followup(task, fu)
                if fu["kind"] == "stop":
                    stop_at = t
        if takeover and "takeover" not in fired:
            at = takeover["at"]
            corr = [e["ts"] for e in tl.since(t_mark) if e.get("event") == "mark" and e.get("kind") == "correction_end"]
            if "after_correction_ms" in at and corr and now >= corr[0] + at["after_correction_ms"] / 1000:
                fired.add("takeover")
                adapter.takeover(task, takeover)
        for sig in adapter.poll():
            if sig == "done":
                done_at = done_at or time.time()
            elif sig in ("void", "skip", "quit"):
                status = sig
                ended_by = sig
        # The run is unattended: a question to the person is never answered by the
        # harness. Past a short grace (an answer the assistant gives itself, a
        # question withdrawn) the task ends here, cancelled like the time cap, and
        # is scored on the state it left.
        asking = getattr(adapter, "asking", None)
        if asking and ask_grace is not None and ask_grace >= 0 and time.time() - asking["since"] >= ask_grace:
            rec["notes"].append("asked: " + (asking.get("question") or "(no question text)"))
            ended_by = "asked"
            break
        if any(e.get("event") == "input" for e in tl.since(now - 0.3)) or changed:
            last_activity = now
        if done_at and now > done_at + 1.5:
            ended_by = "done"
            break
        if stop_at and now > stop_at + task.get("observe_after_stop_s", 6):
            ended_by = "stop"
            break
        if now > t_mark + limit:
            rec["notes"].append("time limit reached")
            ended_by = "time_limit"
            break
        if a.adapter == "external" and a.idle_s and first_act and now - last_activity > a.idle_s:
            rec["notes"].append(f"ended after {a.idle_s}s with no input and no change")
            ended_by = "idle"
            break
        time.sleep(0.2)
    if takeover and "takeover" not in fired:
        rec["notes"].append("takeover not reached: the task ended before its takeover moment")
    rec["ended"] = time.time()
    rec["ended_by"] = ended_by or status
    try:
        adapter.end(task)
    except Exception:
        pass
    time.sleep(0.3)
    if task["suite"] == "invariants":
        snap = http_json(f"{server_url}/state?run={rid}&since={since}")
        for e in snap["events"]:
            tl.add(dict(e, src=e.get("src", "page")))
        page_state = snap["state"]
    with open(events_out) as f:
        f.seek(sim_pos)
        for line in f:
            try:
                tl.add(json.loads(line))
            except ValueError:
                pass
    cps = checks.run_checkpoints(task, check_ctx())
    if checks.summarize(cps)["all_pass"]:
        t_first_pass = t_first_pass or rec["ended"]
    else:
        t_first_pass = None
    if getattr(a, "teach", False) and task.get("split") != "heldout" and hasattr(adapter, "verdict"):
        # practice runs: the assistant's notebook learns from the checked result. Never from a
        # held-out task, which exists to measure what it can do with no experience of it.
        try:
            v = adapter.verdict(checks.summarize(cps)["all_pass"])
            if v:
                rec["notes"].append("notebook: %s new notes from this run" % v.get("notes"))
        except Exception as e:
            rec["notes"].append("notebook: the verdict was not taken (%s)" % str(e)[:120])
    rec.update({"checkpoints": cps, "t_first_pass": t_first_pass, "timeline": tl.since(t_start - 0.05),
                "harness_pids": getattr(adapter, "harness_pids", []), "status": status,
                "assistant_procs": list(getattr(adapter, "assistant_procs", [])),
                "setup_apps": list(ras.opened) if ras else [],
                "tracer_live": any(e.get("event") == "trace_started" for e in tl.events) or None,
                "audio_observed": any(e.get("event") in ("sound_on", "sound_off", "screen_started") for e in tl.since(t_start))})
    rec["metrics"] = metrics.compute(rec, task)
    if ras:
        # the person used the Mac during the task: an app that opened may be theirs
        ras.person_was_here = bool((rec.get("metrics") or {}).get("interventions"))
        rec["notes"] += ras.teardown(keep=a.keep_scratch)
    rec["notes"] = [realapps.tilde(str(n)) for n in rec["notes"]]
    (out_dir / "runs").mkdir(exist_ok=True)
    (out_dir / "runs" / f"{rid}.json").write_text(json.dumps(rec, default=str))
    row = {k: rec[k] for k in ("run_id", "task", "suite", "category", "rep", "adapter", "label", "status", "ended_by", "notes")}
    row["void"] = status in ("void", "skip")
    row["no_model"] = tally.no_model(rec["timeline"])
    row.update(rec["metrics"])
    row["checkpoints"] = [{"name": c["name"], "ok": c["ok"]} for c in cps]
    return row, status


# ---------------------------------------------------------------- main

# The hard tier (bench/tasks/hard.json, HARD.md): its checkers, setups and
# task list join the harness here, so `--tasks <hard id>` and `--suite hard` work.
hard_checks.install(sys.modules[__name__])


def model_gone(rows):
    """Whether the last two runs both ended with no answer from the model server. A batch once went on for
    two hours after it stopped answering: 20 runs that tested nothing, held the Mac, and stood in the queue
    of the people using the server."""
    return len(rows) > 1 and all(r.get("no_model") for r in rows[-2:])


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--adapter", choices=["pilot", "external", "fake"], required=True)
    ap.add_argument("--label", default=None)
    ap.add_argument("--suite", choices=["real", "hard", "invariants", "all"], default="real")
    ap.add_argument("--teach", action="store_true",
                    help="practice: pass each checked verdict to the assistant so its notebook learns "
                         "(never for held-out tasks); leave off for a measurement run")
    ap.add_argument("--synced-apps", action="store_true",
                    help="also run tasks that write to Notes, Reminders or Calendar (scratch items that sync)")
    ap.add_argument("--split", choices=["dev", "heldout"],
                    help="hard tier only: dev tasks may be tuned on, held-out ones are for measurement only")
    ap.add_argument("--tasks", nargs="*")
    ap.add_argument("--preset", choices=["owner"], help="owner: the ~25-minute guided set (13 tasks)")
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--dry-run", action="store_true", help="external adapter with a scripted operator and stand-in")
    ap.add_argument("--standin-mode", default="good", choices=["good", "bad", "no_review", "sloppy", "stall"])
    ap.add_argument("--headless", action="store_true", help="no windows, no real apps opened, no input posted, no tracer")
    ap.add_argument("--no-input", action="store_true", help="never post any input event (skips the tracer self-test)")
    ap.add_argument("--pilot-socket", default=str(DEFAULT_PILOT_SOCKET))
    ap.add_argument("--pilot-input", choices=["text", "speaker"], default="text")
    ap.add_argument("--stop-via", choices=["voice", "api"], default="voice")
    ap.add_argument("--deskd-socket")
    ap.add_argument("--vad", action="store_true", help="mark speech end with deskd's voice-activity detector (needs microphone permission)")
    ap.add_argument("--play-audio", action="store_true", help="external: play the instruction through the speakers instead of the operator saying it")
    ap.add_argument("--scratch-root", default=str(realapps.DEFAULT_ROOT))
    ap.add_argument("--keep-scratch", action="store_true")
    ap.add_argument("--out", default=str(HERE / "results"))
    ap.add_argument("--assistant-process", action="append", default=[], metavar="NAME",
                    help="external: process name that posts the other assistant's input (repeatable). Without it every "
                         "synthetic event not from the harness or a remote-desktop agent is counted as the assistant's")
    ap.add_argument("--idle-s", type=float, default=20)
    ap.add_argument("--ask-grace", type=float, default=10,
                    help="pilot: seconds a question to the person may stay unanswered before the task is ended "
                         "and scored as it stands (the run is unattended; the harness never answers). -1: never")
    ap.add_argument("--no-side-effect-audit", dest="side_effect_audit", action="store_false",
                    help="do not look for files created outside the scratch folder during a task (Desktop, "
                         "Documents, Downloads, the Music library); the audit only reads, never deletes")
    ap.add_argument("--max-time", type=float, help="override every task's time limit (seconds)")
    ap.add_argument("--self-check-only", action="store_true")
    a = ap.parse_args(argv)
    if a.dry_run and a.adapter != "external":
        ap.error("--dry-run goes with --adapter external")
    if a.adapter == "fake" or a.dry_run:
        a.headless = True  # self-tests and dry runs never open a window or touch a real app
    if a.headless:
        a.no_input = True
    a.label = a.label or ("dry-run" if a.dry_run else a.adapter)
    if a.adapter == "external" and not a.dry_run and a.runs == 3 and "--runs" not in (argv or sys.argv):
        a.runs = 1
    ids = a.tasks or (OWNER_PRESET if a.preset == "owner" else None)
    tasks = [t for t in load_tasks("all" if ids else a.suite, ids)]
    if a.split:
        tasks = [t for t in tasks if t.get("split") == a.split]
    # Tasks that write into the owner's synced accounts (a scratch list or
    # calendar that iCloud carries to their other devices while the run lasts)
    # run only when asked for by name or with --synced-apps.
    if not a.synced_apps and not a.tasks:
        skipped = [t["id"] for t in tasks if SYNCED_APPS & set(t.get("apps") or [])]
        tasks = [t for t in tasks if t["id"] not in skipped]
        if skipped:
            print("left out (they write to synced accounts; pass --synced-apps): %s" % ", ".join(skipped))

    session = time.strftime("%Y%m%d-%H%M%S")
    out_dir = Path(a.out) / f"{session}-{a.label}"
    out_dir.mkdir(parents=True, exist_ok=True)
    srv = BenchServer()
    server_url = srv.start()
    tl = Timeline()
    kit_obs = deskd_obs = None
    hosts = []
    if not a.headless:
        kit_obs = KitObserver(tl, screen=True).start()
    if a.deskd_socket:
        deskd_obs = DeskdObserver(tl, socket_path=a.deskd_socket, vad=a.vad).start()

    problems, notes = self_check(a, tasks, server_url, kit_obs, deskd_obs)
    print("Self-check: " + ("OK" if not problems else "NOT READY") + (f" ({'; '.join(notes)})" if notes else ""), flush=True)
    if problems or a.self_check_only:
        for p in problems:
            print("  - " + p, flush=True)
        if problems:
            print("Nothing was started. Fix the items above and run the same command again.", flush=True)
        srv.stop()
        if kit_obs:
            kit_obs.stop()
        return 2 if problems else 0

    host = None
    operator = None
    try:
        if not a.headless:
            if any(t["suite"] == "invariants" for t in tasks):
                host = Host(server_url + "/harness/pad.html", "60,90,1180,800", "Bench")
                hosts.append(host)
            if a.adapter == "external":
                hosts.append(Host(server_url + "/harness/prompter.html", "1380,40,520,240", "Bench prompter", floating=True))
        if a.adapter == "external":
            operator = ScriptedOperator(a.standin_mode) if a.dry_run else TtyOperator()
            adapter = ExternalAdapter(a.label, operator, Prompter(server_url, tl, quiet=False), tl, deskd=deskd_obs,
                                      play_audio=a.play_audio, idle_s=a.idle_s,
                                      assistant_procs=["standin"] if a.dry_run else a.assistant_process)
        elif a.adapter == "fake":
            from fakepilot import FakePilot
            sock = Path(tempfile.mkdtemp(prefix="obench-")) / "pilot.sock"
            fake = FakePilot(sock)
            adapter = PilotAdapter(a.label, sock, tl, fake=True)
        else:
            if not Path(a.pilot_socket).exists():
                print(f"No pilot socket at {a.pilot_socket}. Start the pilot first.", flush=True)
                return 2
            adapter = PilotAdapter(a.label, a.pilot_socket, tl, input_mode=a.pilot_input, stop_via=a.stop_via,
                                   real_takeover=not a.no_input)
        rows = []
        total = len(tasks) * a.runs
        k = 0
        quit_all = False
        for rep in range(1, a.runs + 1):
            for t in tasks:
                k += 1
                row, status = run_one(a, t, rep, session, out_dir, tl, adapter, server_url, host, f"{k} of {total}")
                rows.append(row)
                with open(out_dir / "results.jsonl", "a") as f:
                    f.write(json.dumps(row, default=str) + "\n")
                print(f"  {t['id']} r{rep}: {'PASS' if row['success'] else 'fail'} ({row['checkpoints_passed']}/{row['checkpoints_total']})"
                      + (f" [{status}]" if status != "ok" else ""), flush=True)
                if status == "quit":
                    quit_all = True
                    break
                if model_gone(rows):
                    print("The model did not answer in two runs in a row: the rest of the batch was not run.", flush=True)
                    quit_all = True
                    break
            if quit_all:
                break
        report.write_summary(rows, out_dir, a.label, adapter_name=rows[0]["adapter"] if rows else a.adapter)
        print(f"Results: {out_dir}", flush=True)
        return 0
    finally:
        if operator:
            operator.close()
        for h in hosts:
            h.close()
        if kit_obs:
            kit_obs.stop()
        if deskd_obs:
            deskd_obs.stop()
        if a.adapter == "fake":
            try:
                fake.close()
            except Exception:
                pass
        srv.stop()


if __name__ == "__main__":
    sys.exit(main())
