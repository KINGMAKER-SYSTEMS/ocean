#!/usr/bin/env python3
"""Runs phone action plans inside a session's viewer sidecar with ``docker exec``.

The spec puts adb in the viewer, which shares the phone's network namespace,
so adbd (127.0.0.1:5555 there) is never reachable from the pool host or the
network. ``DockerExecRunner`` is the only code here that starts a process;
``perform`` composes plan, run and parse, and tests swap in a fake runner.

Every step is bounded twice: coreutils ``timeout`` inside the container kills
the adb client, and a host-side timer kills ``docker exec`` slightly later in
case the daemon itself hangs. stdout is read up to the plan's cap plus one
byte. Anything larger is killed and refused, never buffered whole. stderr is
discarded, so no device or Docker text reaches an error message.
"""

from __future__ import annotations

import subprocess
import threading

import phone_actions as actions
from phone_actions import PoolError

HOST_GRACE_SECONDS = 5.0


class DockerExecRunner:
    """Runs plan steps as ``docker exec [--interactive] <target> timeout ... adb ...``."""

    def __init__(self, command=("docker",)):
        self.command = tuple(command)

    def argv(self, target, step, timeout_seconds, interactive=False):
        """Exact host argv for one step."""
        seconds = str(max(1, int(timeout_seconds)))
        return [
            *self.command, "exec", *(["--interactive"] if interactive else []), target,
            "timeout", "--kill-after=2", seconds, *step,
        ]

    def run(self, target, plan):
        """Run every step in order and return the last step's stdout (bounded)."""
        output = b""
        for index, step in enumerate(plan.steps):
            last = index == len(plan.steps) - 1
            stdin_path = plan.stdin_path if last else None
            output = self._bounded(
                self.argv(target, step, plan.timeout_seconds, stdin_path is not None),
                plan.action,
                plan.timeout_seconds + HOST_GRACE_SECONDS,
                plan.max_output_bytes if last else actions.SMALL_OUTPUT_BYTES,
                stdin_path,
            )
        return output

    def _bounded(self, argv, action, timeout, cap, stdin_path):
        timed_out = threading.Event()
        stdin = None
        try:
            stdin = open(stdin_path, "rb") if stdin_path is not None else subprocess.DEVNULL
            proc = subprocess.Popen(argv, stdin=stdin, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        except OSError as exc:
            if stdin not in (None, subprocess.DEVNULL):
                stdin.close()
            raise PoolError(503, "runtime_unavailable", f"phone {action} could not run") from exc

        def expire():
            timed_out.set()
            proc.kill()

        timer = threading.Timer(timeout, expire)
        timer.start()
        try:
            data = proc.stdout.read(cap + 1)
            if len(data) > cap:
                proc.kill()
                raise PoolError(502, "output_too_large", f"phone {action} output exceeded {cap} bytes")
            returncode = proc.wait()
        finally:
            timer.cancel()
            proc.stdout.close()
            if proc.poll() is None:
                proc.kill()
                proc.wait()
            if stdin is not subprocess.DEVNULL:
                stdin.close()
        # coreutils timeout exits 124 (TERM) or 137 (KILL) when the in-container limit fires.
        if timed_out.is_set() or returncode in (124, 137):
            raise PoolError(504, "action_timeout", f"phone {action} timed out")
        if returncode != 0:
            raise PoolError(502, "action_failed", f"phone {action} exited {returncode}")
        return data


def perform(runner, target, device, action, params=None):
    """Build, run and parse one action: the whole pool-side path for ``POST /sessions/{id}/phone``."""
    plan = actions.build_plan(device, action, params)
    return actions.parse_output(plan, runner.run(target, plan))
