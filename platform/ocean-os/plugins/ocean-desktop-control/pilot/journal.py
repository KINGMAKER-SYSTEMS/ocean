"""Per-task JSONL journal, task index, and continuity context.

Files are owner-only. The journal never stores screenshots (only a hash) and
never stores text typed into secure fields; other typed text is truncated to
200 characters before it gets here."""

import json
import os
import threading
import time
from typing import Any, Dict, List, Optional

from .observe import one_line


def _mkdir_private(path: str) -> None:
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
                                                one_line(out.get("summary"), 300)))
        lo = ctx.get("last_observation")
        if lo:
            lines.append("Screen at the end: app %s, window %s; %s" % (
                one_line(lo.get("app"), 100), one_line(lo.get("window"), 200),
                one_line("; ".join(str(t) for t in (lo.get("top") or [])), 400)))
        return "\n".join(lines)
