#!/usr/bin/env python3
"""Offline contract checks for the automatic root workflows.

The owner's plan of 2026-12-22 replaced the older rule of two build
jobs without separate tests, lint or audit: every package is tested on every
pull request that can affect it, side by side, and two last jobs with the
required names say whether all of it passed. The AUTOMATIC_TRIGGERS allowlist below is the single
authorization source for automatic triggers (issue #712). Release workflows keep
their own manual, tag and schedule authority, documented in .github/AGENTS.md.
Add an entry only with a recorded authorization decision.
"""

import json
import os
import pathlib
import re
import subprocess
import sys
import textwrap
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

# Required check -> the output of `scope` that says whether a change can affect it.
REQUIRED = {"build-ocean": "ocean", "build-surface": "surface"}
# The one job with an output of its own, which is false more often.
RARER = {"mac-daemon": ("mac", "ocean")}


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


def value(job: str, key: str) -> str:
    """The value of a job's own one-line key."""
    return re.search(rf"^ {{4}}{key}: (.+)$", job, re.M)[1]


def commands(job: str, program: str) -> list:
    """Every line of a job's steps that starts with `program`."""
    return re.findall(rf"^ {{6,}}(?:- )?(?:run: )?({program}\b.*)$", job, re.M)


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
        # YAML aliases of one-line values, such as `if: *ocean`.
        anchors = dict(re.findall(r": &([\w-]+) (\S.*)$", self.text, re.M))
        self.conditions = {name: value(job, "if") for name, job in self.jobs.items() if name != "scope"}
        for name, condition in self.conditions.items():
            alias = condition.split()[0].lstrip("&*")
            self.conditions[name] = anchors.get(alias, condition)
        self.needs = {name: set(value(self.jobs[name], "needs").strip("[]").split(", ")) for name in REQUIRED}

    def test_the_required_names_are_the_last_jobs_and_always_run(self):
        self.assertEqual(value(self.jobs["build-ocean"], "name"), "Build Ocean")
        self.assertEqual(value(self.jobs["build-surface"], "name"), "Build Surface")
        for name, component in REQUIRED.items():
            self.assertEqual(self.conditions[name], "always()")
            self.assertIn(f"COMPONENT: {component}\n", self.jobs[name])
            self.assertIn("NEEDS: ${{ toJSON(needs) }}", self.jobs[name])
            self.assertRegex(self.jobs[name], r"steps: [&*]verdict\b")

    def test_each_last_job_needs_every_job_its_component_selects(self):
        for name, component in REQUIRED.items():
            selected = {job for job, condition in self.conditions.items()
                        if f"needs.scope.outputs.{component} != 'false'" in condition}
            selected |= {job for job, (_, wider) in RARER.items() if wider == component}
            self.assertEqual(self.needs[name], selected | {"scope", "rules"})
        self.assertEqual(set.union(set(REQUIRED), *self.needs.values()), set(self.jobs),
                         "a job that no required check needs can fail unseen")

    def test_only_a_change_that_cannot_affect_a_job_leaves_it_out(self):
        self.assertEqual(self.conditions["rules"], "${{ !cancelled() }}")
        for name in set(self.jobs) - set(REQUIRED) - {"scope", "rules"}:
            output = RARER[name][0] if name in RARER else "(ocean|surface)"
            self.assertRegex(self.conditions[name], re.compile(
                r"^\$\{\{ !cancelled\(\) && \(needs\.scope\.result != 'success'"
                rf"( \|\| needs\.scope\.outputs\.{output} != 'false')+\) \}}\}}$"), name)

    def verdict(self, component, scope="success", output="true", mac="true", **results):
        """Exit status of the last job's real script for these job results."""
        script = textwrap.dedent(re.search(r"run: \|\n((?: {10}.*\n)+)", self.text[self.text.index("&verdict"):])[1])
        needs = {job: {"result": "success", "outputs": {}} for job in self.needs[f"build-{component}"]}
        needs["scope"] = {"result": scope, "outputs": {component: output, "mac": mac}}
        for job, result in results.items():
            needs[job.replace("_", "-")]["result"] = result
        return subprocess.run(["bash", "-e", "-c", script], stdout=subprocess.DEVNULL,
                              env={**os.environ, "COMPONENT": component, "NEEDS": json.dumps(needs)}).returncode

    def test_the_verdict_is_green_only_for_success_or_an_unaffected_component(self):
        self.assertEqual(self.verdict("ocean"), 0)
        self.assertEqual(self.verdict("ocean", output="false", daemon="skipped", packages="skipped"), 0)
        self.assertEqual(self.verdict("surface", output="false", surface="skipped"), 0)
        self.assertEqual(self.verdict("ocean", scope="failure", output=""), 0, "everything ran and passed")
        for result in ("failure", "cancelled", "skipped", ""):
            self.assertNotEqual(self.verdict("ocean", daemon=result), 0, result)
            self.assertNotEqual(self.verdict("surface", surface=result), 0, result)
            self.assertNotEqual(self.verdict("ocean", output="false", rules=result), 0, result)
            self.assertNotEqual(self.verdict("ocean", scope="failure", output="false", daemon=result), 0, result)
            self.assertNotEqual(self.verdict("ocean", output="", daemon=result), 0, result)
        for result in ("failure", "cancelled", ""):
            self.assertNotEqual(self.verdict("ocean", output="false", daemon=result), 0, result)
        self.assertEqual(self.verdict("ocean", mac="false", mac_daemon="skipped"), 0)
        self.assertNotEqual(self.verdict("ocean", mac="false", daemon="skipped"), 0, "only the Mac is left out")
        for mac, scope, result in (("true", "success", "skipped"), ("", "success", "skipped"),
                                   ("false", "failure", "skipped"), ("false", "success", "failure")):
            self.assertNotEqual(self.verdict("ocean", scope=scope, mac=mac, mac_daemon=result), 0, (mac, scope, result))

    def test_every_package_of_the_workspace_is_tested_whole(self):
        manifest = (HERE.parent / "platform/ocean-os/Cargo.toml").read_text()
        members = {pathlib.PurePosixPath(path).name
                   for path in re.findall(r'"([^"]+)"', re.search(r"^members = \[(.*?)^\]", manifest, re.M | re.S)[1])}
        tested = set()
        for name, job in self.jobs.items():
            for command in commands(job, "cargo test"):
                self.assertRegex(command, r"^cargo test --locked --no-fail-fast(( -p| --exclude) [\w-]+| --workspace)*$",
                                 "no suite filters or skips a test: fix a failing test instead")
                # The macOS suites repeat some packages; Linux has to cover all of them.
                if "ubuntu-latest" in job:
                    if "--workspace" in command:
                        tested |= members - set(re.findall(r"--exclude ([\w-]+)", command))
                    tested |= set(re.findall(r"-p ([\w-]+)", command))
        self.assertEqual(tested - {"ocean-surface-ui", "ocean-surface-proxy"}, members)

    def test_the_parts_no_package_test_covers(self):
        for job, command in {
            "rules": ["cargo xtask docs-check", 'cd "$package" && cargo fmt --all --check',
                      "platform/ocean-os apps/ocean-surface apps/ocean-surface/crates/ocean-tauri",
                      "run-script-tests.py rules ", "'installers'"],
            "daemon": ["cargo build --locked -p ocean-daemon -p ocean-tui -p ocean-cli -p ocean-acp -p ocean-mcp",
                       "run-script-tests.py daemon"],
            "mac-daemon": ["cargo test --locked --no-fail-fast -p ocean-daemon -p ocean-runtime -p ocean-hands "
                           "-p ocean-spawn -p ocean-walker\n",
                           "cargo check --locked -p ocean-tui --all-targets",
                           "swift test --package-path integrations/ocean-buddy",
                           "swift test --package-path integrations/ocean-imessage"],
            "lint": ["cargo clippy --locked --workspace --all-targets -- -D warnings\n",
                     "cargo deny check ${{ github.event_name == 'pull_request' && 'bans licenses sources' || '' }}\n",
                     "cargo check --locked -p ocean-daemon --features legacy-chromium"],
            "surface-linux": ["cargo test --locked --no-fail-fast -p ocean-surface-ui -p ocean-surface-proxy",
                              "scripts/build-extension.sh", "npm run package", "run-script-tests.py extensions"],
            "surface": ["trunk build --locked", "cargo build --locked -p ocean-surface-proxy",
                        "cargo test --locked --no-fail-fast -p ocean-surface-proxy"],
        }.items():
            for part in command:
                self.assertIn(part, self.jobs[job], job)
        # The desktop app is its own workspace, so its commands name no package.
        self.assertEqual(commands(self.jobs["surface"], "cargo")[-2:], ["cargo build --locked", "cargo test --locked --no-fail-fast"])

    def test_no_step_is_conditional_and_only_the_score_may_fail(self):
        for name, job in self.jobs.items():
            # Steps sit at six spaces; the job's own `if:` is at four.
            self.assertIsNone(re.search(r"^ {6,}(?:- )?if:", job, re.M), name)
        # The score reports and judges nothing: it takes three minutes at most, and comes
        # before the tests, so that a build that fails them has one too.
        steps = self.jobs["daemon"].split("      - name: ")
        reports = [step for step in steps if "continue-on-error" in step]
        self.assertEqual([step.splitlines()[0] for step in reports], ["Score on the old faults", "Keep the score"])
        self.assertEqual(reports, steps[2:4])
        self.assertTrue(steps[1].startswith("Build the five programs\n"))
        self.assertLessEqual(sum(int(re.search(r"timeout-minutes: (\d+)", step)[1]) for step in reports), 3)
        self.assertEqual(self.text.count("continue-on-error"), 2)
        self.assertNotIn("|| true", self.text)

    def test_every_job_is_bounded_and_read_only(self):
        for name, job in self.jobs.items():
            self.assertLessEqual(int(value(job, "timeout-minutes")), 60, name)
        self.assertIn("permissions:\n  contents: read\n", self.text)
        self.assertEqual(re.findall(r"^ +(?!contents)[\w-]+: (?:read|write)$", self.text, re.M), ["      actions: read"])
        self.assertNotIn(": write", self.text)
        self.assertNotIn("secrets.", self.text)
        self.assertEqual(self.text.count("persist-credentials: false"), self.text.count("actions/checkout@"))

    def test_main_keeps_every_run_and_alone_saves_the_cache(self):
        self.assertIn("group: build-${{ github.event_name == 'push' && github.sha || github.ref }}", self.text)
        self.assertIn("cancel-in-progress: ${{ github.event_name != 'push' }}", self.text)
        self.assertIn("    branches: [main]\n", on_section(self.text))
        self.assertEqual(self.text.count("uses: Swatinem/rust-cache@"),
                         self.text.count("save-if: ${{ github.ref == 'refs/heads/main' }}"))

    def test_a_release_waits_for_the_required_names(self):
        sys.path.insert(0, str(HERE.parent / "platform/ocean-os/ops"))
        from auto_release import REQUIRED_JOBS
        self.assertEqual(REQUIRED_JOBS, {value(self.jobs[name], "name") for name in ("scope", *REQUIRED)})


class DevlogAlignment(unittest.TestCase):
    def test_the_github_devlog_names_every_job(self):
        agents = (HERE / "AGENTS.md").read_text()
        self.assertEqual([name for name in job_blocks(source("ci.yml")) if f"`{name}`" not in agents], [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
