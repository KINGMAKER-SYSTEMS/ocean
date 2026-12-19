#!/usr/bin/env python3
"""Offline contract checks for automatic root workflows (issue #712).

Automatic (event-triggered) CI is build-only: the Build workflow selects
changed components and runs the two named build jobs, nothing else. The
AUTOMATIC_TRIGGERS allowlist below is the single authorization source for
automatic triggers. It encodes the root AGENTS.md "Automatic Actions"
contract (small and build-only: changed-component selection, development
profiles, read-only permissions, bounded timeouts, same-ref cancellation)
and john's console decision on issue #712. Release workflows keep their own
manual/tag/schedule authority documented in .github/AGENTS.md Ownership.
Add an entry only with a recorded authorization decision.
"""

import pathlib
import re
import unittest

HERE = pathlib.Path(__file__).resolve().parent
WORKFLOWS = HERE / "workflows"

# Workflow file -> exactly the automatic `on:` events it may carry.
# `workflow_dispatch` is manual, never counts as automatic, and is checked
# separately where a workflow's manual probe must survive. The Build
# workflow's push trigger must stay scoped to main.
AUTOMATIC_TRIGGERS = {
    "ci.yml": {"pull_request", "push"},
    "release.yml": {"push"},
    "auto-release.yml": {"schedule"},
}


def source(name: str) -> str:
    return (WORKFLOWS / name).read_text()


def on_section(text: str) -> str:
    """Lines of the top-level `on:` block (until the next column-0 key)."""
    lines = text.splitlines()
    start = next(i for i, line in enumerate(lines) if line.rstrip() == "on:")
    block = []
    for line in lines[start + 1:]:
        if re.match(r"^[A-Za-z_]", line):
            break
        block.append(line)
    return "\n".join(block)


def on_events(text: str) -> set:
    """Event names declared in the top-level `on:` block."""
    events = set()
    for line in on_section(text).splitlines():
        m = re.match(r"  ([A-Za-z0-9_-]+):\s*(?:#.*)?$", line)
        if m:
            events.add(m.group(1))
    return events


def job_blocks(text: str) -> dict:
    """Top-level job id -> its block text, for the two-space jobs lists used
    by these workflows. Steps and their keys are indented deeper than two."""
    lines = text.splitlines()
    start = lines.index("jobs:")
    jobs = {}
    current = None
    for line in lines[start + 1:]:
        m = re.match(r"  ([A-Za-z0-9_-]+):\s*$", line)
        if m:
            current = m.group(1)
            jobs[current] = []
        elif re.match(r"^[A-Za-z_]", line):
            break
        elif current is not None:
            jobs[current].append(line)
    return {name: "\n".join(body) for name, body in jobs.items()}


class AutomaticTriggerAllowlist(unittest.TestCase):
    def test_unknown_workflows_have_no_automatic_triggers(self):
        for path in sorted(WORKFLOWS.glob("*.y*ml")):
            if path.name in AUTOMATIC_TRIGGERS:
                continue
            extra = on_events(path.read_text()) - {"workflow_dispatch"}
            self.assertEqual(
                extra, set(),
                f"{path.name} is wired to automatic triggers but is outside the "
                "AUTOMATIC_TRIGGERS allowlist in .github/test-ci-contract.py; "
                "authorize it there first or make it workflow_dispatch-only",
            )

    def test_allowlisted_triggers_are_exactly_authorized(self):
        for name, allowed in AUTOMATIC_TRIGGERS.items():
            events = on_events(source(name)) - {"workflow_dispatch"}
            self.assertEqual(events, allowed, f"{name} automatic triggers drifted")


class BuildWorkflowContract(unittest.TestCase):
    def setUp(self):
        self.text = source("ci.yml")
        self.jobs = job_blocks(self.text)

    def test_keeps_the_scope_job_and_the_two_build_jobs(self):
        self.assertEqual(
            set(self.jobs), {"scope", "ocean-os", "ocean-surface"},
            "the automatic Build workflow must stay one scope job plus two build jobs",
        )
        for job, label in (
            ("scope", "name: Build scope"),
            ("ocean-os", "name: Build Ocean"),
            ("ocean-surface", "name: Build Surface"),
        ):
            self.assertIn(label, self.jobs[job], job)

    def test_manual_dispatch_and_main_push_survive(self):
        on = on_section(self.text)
        self.assertIn("workflow_dispatch:", on)
        self.assertIn("branches: [main]", on)

    def test_build_jobs_stay_conditional_on_scope_selection(self):
        self.assertIn("python3 .github/build-scope.py", self.jobs["scope"])
        self.assertIn("fetch-depth: 0", self.jobs["scope"])
        self.assertIn("needs: scope", self.jobs["ocean-os"])
        self.assertIn("needs: scope", self.jobs["ocean-surface"])
        self.assertIn("needs.scope.result != 'success' || needs.scope.outputs.ocean == 'true'",
                      self.jobs["ocean-os"])
        self.assertIn("needs.scope.result != 'success' || needs.scope.outputs.surface == 'true'",
                      self.jobs["ocean-surface"])

    def test_build_ocean_is_one_locked_build_step_without_test_steps(self):
        runs = [line.strip() for line in self.jobs["ocean-os"].splitlines()
                if line.strip().startswith("- run:")]
        self.assertEqual(runs, [
            "- run: cargo build --locked -p ocean-daemon -p ocean-tui -p ocean-cli "
            "-p ocean-acp -p ocean-mcp",
        ], "Build Ocean must stay a single locked build step")
        self.assertNotIn("cargo test", self.text)
        self.assertNotIn("--skip", self.text)

    def test_build_surface_keeps_only_real_artifact_builds(self):
        surface = self.jobs["ocean-surface"]
        for command in (
            "trunk build --locked",
            "cargo build -p ocean-surface-proxy --locked",
            "cargo build --locked",
            "npm ci",
            "npm run package",
        ):
            self.assertIn(command, surface, command)
        self.assertNotIn("npm test", self.text)
        self.assertNotIn("npm run test", self.text)

    def test_timeouts_keep_the_authorized_bounds(self):
        self.assertTrue(re.search(r"^\s*timeout-minutes: 5$", self.jobs["scope"], re.M))
        self.assertTrue(re.search(r"^\s*timeout-minutes: 40$", self.jobs["ocean-os"], re.M),
                        "Build Ocean keeps its 40-minute build timeout")
        self.assertTrue(re.search(r"^\s*timeout-minutes: 60$", self.jobs["ocean-surface"], re.M))

    def test_read_only_permissions_and_same_ref_cancellation(self):
        self.assertIn("permissions:\n  contents: read", self.text)
        self.assertIn("group: build-${{ github.workflow }}-${{ github.ref }}", self.text)
        self.assertIn("cancel-in-progress: true", self.text)
        self.assertEqual(self.text.count("persist-credentials: false"),
                         self.text.count("actions/checkout@"))


class DevlogAlignment(unittest.TestCase):
    def test_github_devlog_states_the_build_only_contract(self):
        agents = (HERE / "AGENTS.md").read_text()
        normalized = " ".join(agents.split())
        self.assertIn(
            "one inexpensive scope job plus the two conditional build jobs",
            normalized,
        )
        self.assertIn("without test suites inside the build jobs", normalized)
        self.assertNotIn("test suites as steps", agents)
        self.assertNotIn("added 2026-12-11", agents)
        self.assertNotIn("cargo test", agents)
        self.assertIn("test-ci-contract.py", agents)


if __name__ == "__main__":
    unittest.main(verbosity=2)
