"""Per-task JSONL journal, task index, and continuity context.

Files are owner-only. The journal never stores screenshots (only a hash) and
never stores text typed into secure fields; other typed text is truncated to
200 characters before it gets here."""

import json
import os
import re
import stat
import threading
import time
from typing import Any, Dict, List, Optional

from .observe import one_line


# A task journal the pilot wrote: 20261220-142233-a1b2c3.jsonl
TASK_FILE = re.compile(r"^(\d{8}-\d{6}-[0-9a-f]{6})\.jsonl$")


def _mkdir_private(path: str) -> None:
    """Create `path` owner-only. A folder that is already there is left as
    it is: it may be one the person pointed the pilot at."""
    if os.path.isdir(path):
        return
    os.makedirs(path, mode=0o700, exist_ok=True)
    try:
        os.chmod(path, 0o700)
    except OSError:
        pass


class Journal(object):
    def __init__(self, state_dir: str):
        self.state_dir = state_dir
        self.tasks_dir = os.path.join(state_dir, "tasks")
        _mkdir_private(state_dir)
        _mkdir_private(self.tasks_dir)
        self.index_path = os.path.join(self.tasks_dir, "index.jsonl")
        self._lock = threading.Lock()

    def _append(self, path: str, rec: Dict[str, Any]) -> None:
        line = json.dumps(rec, ensure_ascii=False, separators=(",", ":"), default=str) + "\n"
        with self._lock:
            fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
            try:
                os.write(fd, line.encode("utf-8"))
            finally:
                os.close(fd)

    def task_path(self, task_id: str) -> str:
        safe = "".join(ch for ch in task_id if ch.isalnum() or ch in "-_")
        return os.path.join(self.tasks_dir, safe + ".jsonl")

    def write(self, task_id: str, kind: str, data: Dict[str, Any]) -> None:
        rec = {"ts": round(time.time(), 3), "kind": kind}
        rec.update(data)
        self._append(self.task_path(task_id), rec)

    def index(self, entry: Dict[str, Any]) -> None:
        self._append(self.index_path, entry)

    # ---- retention -------------------------------------------------------
    def prune(self, keep_tasks: int = 200, max_age_days: int = 30, now: Optional[float] = None) -> int:
        """Drop the journals (and saved frames) of all but the newest
        `keep_tasks` tasks, and of any task older than `max_age_days`. Only
        files the pilot named itself are touched. Returns how many tasks
        went. 0 for either limit turns that limit off."""
        now = time.time() if now is None else now
        found = []
        try:
            names = os.listdir(self.tasks_dir)
        except OSError:
            return 0
        for name in names:
            m = TASK_FILE.match(name)
            if not m:
                continue
            p = os.path.join(self.tasks_dir, name)
            try:
                st = os.lstat(p)
            except OSError:
                continue
            if stat.S_ISREG(st.st_mode):
                found.append((st.st_mtime, m.group(1), p))
        found.sort(reverse=True)
        gone = []
        for i, (mtime, tid, p) in enumerate(found):
            too_many = keep_tasks > 0 and i >= keep_tasks
            too_old = max_age_days > 0 and now - mtime > max_age_days * 86400.0
            if too_many or too_old:
                gone.append((tid, p))
        if not gone:
            return 0
        with self._lock:
            for tid, p in gone:
                try:
                    os.unlink(p)
                except OSError:
                    pass
                self._drop_frames(tid)
            dead = set(tid for tid, _ in gone)
            try:
                with open(self.index_path, "r", encoding="utf-8") as fh:
                    lines = fh.readlines()
            except OSError:
                lines = []
            kept = []
            for line in lines:
                try:
                    tid = json.loads(line).get("id")
                except (ValueError, AttributeError):
                    continue
                if tid not in dead:
                    kept.append(line if line.endswith("\n") else line + "\n")
            if lines:
                tmp = self.index_path + ".tmp"
                fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | getattr(os, "O_NOFOLLOW", 0), 0o600)
                try:
                    os.write(fd, "".join(kept).encode("utf-8"))
                finally:
                    os.close(fd)
                os.replace(tmp, self.index_path)
        return len(gone)

    def _drop_frames(self, task_id: str) -> None:
        d = os.path.join(self.state_dir, "frames", task_id)
        try:
            if not stat.S_ISDIR(os.lstat(d).st_mode):
                return
            for name in os.listdir(d):
                p = os.path.join(d, name)
                if stat.S_ISREG(os.lstat(p).st_mode):
                    os.unlink(p)
            os.rmdir(d)
        except OSError:
            pass

    # ---- reading ---------------------------------------------------------
    def tasks(self, limit: int = 50) -> List[Dict[str, Any]]:
        latest = {}  # type: Dict[str, Dict[str, Any]]
        order = []   # type: List[str]
        try:
            with open(self.index_path, "r", encoding="utf-8") as fh:
                for line in fh:
                    try:
                        e = json.loads(line)
                    except ValueError:
                        continue
                    tid = e.get("id")
                    if not tid:
                        continue
                    if tid not in latest:
                        order.append(tid)
                        latest[tid] = {}
                    latest[tid].update(e)
        except OSError:
            return []
        out = [latest[t] for t in order]
        out.sort(key=lambda e: e.get("started") or 0, reverse=True)
        return out[:limit]

    def history(self, task_id: str, limit: Optional[int] = None) -> List[Dict[str, Any]]:
        out = []
        try:
            with open(self.task_path(task_id), "r", encoding="utf-8") as fh:
                for line in fh:
                    try:
                        out.append(json.loads(line))
                    except ValueError:
                        continue
        except OSError:
            return []
        if limit:
            out = out[-int(limit):]
        return out

    def context_for(self, task_id: str, max_steps: int = 12) -> Optional[Dict[str, Any]]:
        """Compact continuity context: goal, steps taken, outcome, last screen."""
        recs = self.history(task_id)
        if not recs:
            return None
        goal = None
        steps = []
        outcome = None
        last_obs = None
        say = None
        for r in recs:
            k = r.get("kind")
            if k == "task_start":
                goal = r.get("goal")
            elif k == "goal_update":
                goal = r.get("goal")
            elif k == "event" and r.get("event") == "step":
                a = r.get("action") or {}
                desc = a.get("desc") or a.get("do")
                steps.append("%s%s" % (desc, "" if r.get("ok") else " (failed: %s)" % r.get("error")))
            elif k == "observation":
                last_obs = r.get("summary")
            elif k == "event" and r.get("event") == "task_done":
                outcome = {"ok": r.get("ok"), "summary": r.get("summary")}
            elif k == "model_reply" and r.get("say"):
                say = r.get("say")
        return {"task_id": task_id, "goal": goal, "steps": steps[-max_steps:],
                "steps_total": len(steps), "outcome": outcome, "last_observation": last_obs,
                "last_say": say}

    @staticmethod
    def context_text(ctx: Dict[str, Any]) -> str:
        """The earlier task as prompt context. Everything in it that came from
        the screen or a model is made single-line (observe.one_line), so it
        cannot add lines of its own to the prompt."""
        lines = ["Earlier task %s: %s" % (one_line(ctx.get("task_id"), 60), one_line(ctx.get("goal"), 500))]
        if ctx.get("steps"):
            lines.append("Steps taken (%d total, last shown):" % int(ctx.get("steps_total", 0) or 0))
            lines.extend("  - " + one_line(s, 300) for s in ctx["steps"])
        out = ctx.get("outcome")
        if out:
            lines.append("Outcome: %s - %s" % ("done" if out.get("ok") else "not finished",
                                                one_line(out.get("summary"), 1200)))
        lo = ctx.get("last_observation")
        if lo:
            lines.append("Screen at the end: app %s, window %s; %s" % (
                one_line(lo.get("app"), 100), one_line(lo.get("window"), 200),
                one_line("; ".join(str(t) for t in (lo.get("top") or [])), 400)))
        return "\n".join(lines)
