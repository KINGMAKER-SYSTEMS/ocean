"""Config-validation check: only authorized workflows may trigger automatically.

The standing user's instruction (reconfirmed 2026-12-17 by john via console on
issue #712) is build-only automatic CI, scoped to the authorized Build jobs.
`.github/automatic-triggers.json` is the single readable allowlist; its
`_authorization` comment names the authorization source. Every workflow in
`.github/workflows/` must be allowlisted, and every automatic trigger it
declares (`pull_request`, `push`, `schedule`, plus `pull_request_target` and
`workflow_run`) must be in the allowlist. Violations hard-fail.
"""
import json
import pathlib
import re
import unittest

WORKFLOWS = pathlib.Path(__file__).resolve().parent / 'workflows'
ALLOWLIST = pathlib.Path(__file__).resolve().parent / 'automatic-triggers.json'

AUTOMATIC_TRIGGERS = {
    'pull_request', 'pull_request_target', 'push', 'schedule', 'workflow_run',
}


def _automatic_triggers(workflow_text):
    """Return the automatic event names from a workflow's `on:` block."""
    events = set()
    head = workflow_text.split('\njobs:', 1)[0]
    for match in re.finditer(r'^\s{2}(pull_request_target|pull_request|push|schedule|workflow_run):\s*$', head, re.M):
        events.add(match.group(1))
    return events


class AutomaticTriggerAllowlistTests(unittest.TestCase):
    def test_allowlist_names_the_authorization_source(self):
        allowlist = json.loads(ALLOWLIST.read_text())
        self.assertIn('john via console on issue #712', allowlist['_authorization'])

    def test_every_workflow_is_allowlisted_with_only_automatic_declared_triggers(self):
        allowlist = json.loads(ALLOWLIST.read_text())
        workflows = sorted(path.name for path in WORKFLOWS.glob('*.yml'))
        offenders = []
        for name in workflows:
            if name not in allowlist['workflows']:
                offenders.append(f'{name}: not in the automatic-trigger allowlist')
                continue
            declared = _automatic_triggers((WORKFLOWS / name).read_text())
            allowed = set(allowlist['workflows'][name])
            for trigger in sorted(declared):
                if trigger not in allowed:
                    offenders.append(f'{name}: automatic trigger {trigger} is not authorized')
        self.assertEqual(offenders, [])

    def test_allowlist_covers_declared_triggers_of_the_real_workflows(self):
        allowlist = json.loads(ALLOWLIST.read_text())
        self.assertEqual(set(allowlist['workflows']['ci.yml']), {'pull_request', 'push'})
        self.assertEqual(set(allowlist['workflows']['release.yml']), {'push'})
        self.assertIn('schedule', allowlist['workflows']['auto-release.yml'])


if __name__ == '__main__':
    unittest.main()
