"""Verify Build Ocean stays a build job: no broad automatic test suites.

The 2026-12-11 authorized scope (regressed by PR #682) is: a scope-selection
job plus the two real build jobs `Build Ocean` and `Build Surface`. Build
Ocean compiles the runtime crates; it must not run broad automatic
`cargo test` suites or carry a daemon skip list, and its timeout stays at
the pre-regression 40 minutes. The user's standing instruction is build-only
CI; this check hard-fails on any return to the broad automatic test suites.
"""
import pathlib
import re
import unittest

WORKFLOW = pathlib.Path(__file__).resolve().parent.parent / '.github' / 'workflows' / 'ci.yml'


def _workflow_text():
    return WORKFLOW.read_text()


def _top_level_jobs(text):
    """Yield {job_key: [job-block lines]} for ci.yml's two-space indented jobs."""
    jobs = {}
    current = None
    in_jobs = False
    for line in text.splitlines():
        if not line.strip() or line.lstrip().startswith('#'):
            continue
        indent = len(line) - len(line.lstrip(' '))
        if indent == 0:
            in_jobs = line.strip() == 'jobs:'
            current = None
            continue
        if not in_jobs:
            continue
        if indent == 2 and line.rstrip().endswith(':'):
            current = line.strip().rstrip(':')
            jobs[current] = []
        elif indent > 2 and current is not None:
            jobs[current].append(line)
    return jobs


def _job_name(lines):
    for line in lines:
        stripped = line.strip()
        if stripped.startswith('name:'):
            value = stripped.split(':', 1)[1].strip().strip("'\"")
            value = re.sub(r'\$\{\{.*?\}\}', '', value).strip()
            return value
    return None


def _job_scalar(lines, key):
    for line in lines:
        stripped = line.strip()
        if stripped.startswith(key + ':'):
            return stripped.split(':', 1)[1].strip().strip("'\"")
    return None


class BuildOnlyCiTests(unittest.TestCase):
    def test_jobs_are_scope_plus_the_two_authorized_build_jobs(self):
        jobs = _top_level_jobs(_workflow_text())
        self.assertEqual(
            sorted(jobs),
            ['ocean-os', 'ocean-surface', 'scope'],
        )
        self.assertEqual(_job_name(jobs['scope']), 'Build scope')
        self.assertEqual(_job_name(jobs['ocean-os']), 'Build Ocean')
        self.assertEqual(_job_name(jobs['ocean-surface']), 'Build Surface')

    def test_build_ocean_timeout_is_bounded_at_40_minutes(self):
        job = _top_level_jobs(_workflow_text())['ocean-os']
        self.assertEqual(_job_scalar(job, 'timeout-minutes'), '40')

    def test_build_ocean_runs_no_cargo_test(self):
        for job_key in ('scope', 'ocean-os'):
            lines = _top_level_jobs(_workflow_text())[job_key]
            offenders = [line.strip() for line in lines if 'cargo test' in line]
            self.assertEqual(offenders, [], job_key)

    def test_daemon_skip_list_is_gone(self):
        self.assertNotIn('--skip', _workflow_text())

    def test_triggers_stay_automatic_on_pull_request_and_main_push(self):
        text = _workflow_text()
        head = text.split('jobs:', 1)[0]
        self.assertIn('pull_request:', head)
        self.assertIn('branches: [main]', head)

    def test_required_build_steps_are_preserved(self):
        jobs = _top_level_jobs(_workflow_text())
        ocean = '\n'.join(jobs['ocean-os'])
        self.assertIn('cargo build --locked -p ocean-daemon -p ocean-tui -p ocean-cli -p ocean-acp -p ocean-mcp', ocean)
        surface = '\n'.join(jobs['ocean-surface'])
        self.assertIn('trunk build --locked', surface)
        self.assertIn('cargo build -p ocean-surface-proxy --locked', surface)
        self.assertIn('npm run package', surface)

    def test_read_only_permissions_and_same_ref_cancellation(self):
        text = _workflow_text()
        self.assertIn('contents: read', text)
        self.assertIn("group: build-${{ github.workflow }}-${{ github.ref }}", text)
        self.assertIn('cancel-in-progress: true', text)


if __name__ == '__main__':
    unittest.main()
