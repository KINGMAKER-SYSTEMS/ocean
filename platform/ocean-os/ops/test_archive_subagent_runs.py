import json
import os
import pathlib
import subprocess
import sys
import tempfile
import unittest

SCRIPT = pathlib.Path(__file__).with_name('archive_subagent_runs.py')
STATES = ['completed', 'failed', 'cancelled', 'lost', 'queued', 'running', 'waiting_for_permission', 'cancelling']


class ArchiveTest(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = pathlib.Path(folder.name, 'ocean/subagents')
        self.folder.mkdir(parents=True)
        self.saved = {
            'schema_version': 2,
            'runs': {f'run-{state}': {
                'run_id': f'run-{state}', 'status': state, 'task': 'look é', 'output': f'report {state}',
                'decision_token': f'token-{state}', 'turns': [{'turn_id': '1', 'decision_token': 'token-turn'}],
            } for state in STATES},
            'dispatches': {'one': {'dispatch_id': 'one', 'phase': 'accepted', 'decision_token': 'token-sent'}},
        }

    def save(self):
        self.folder.joinpath('runs.json').write_text(json.dumps(self.saved))

    def archive(self, *arguments):
        environment = {'PATH': os.environ['PATH'], 'XDG_STATE_HOME': str(self.folder.parent.parent)}
        return subprocess.run([sys.executable, '-B', SCRIPT, *arguments], env=environment,
                              capture_output=True, text=True, timeout=60)

    def refuses(self, why):
        before = sorted(path.name for path in self.folder.iterdir())
        done = self.archive()
        self.assertEqual((done.returncode, done.stdout), (1, ''))
        self.assertIn(why, done.stderr)
        self.assertNotIn('token-', done.stderr)
        self.assertEqual(sorted(path.name for path in self.folder.iterdir()), before)

    def test_every_run_is_kept_without_a_secret_and_the_original_stays(self):
        self.save()
        original = self.folder.joinpath('runs.json')
        before = original.read_bytes()
        done = self.archive()
        self.assertEqual((done.returncode, done.stderr), (0, ''))
        self.assertEqual(done.stdout, 'runs: 8\nabandoned: 4\nsecrets removed: 17\n')
        self.assertEqual(original.read_bytes(), before)

        path = self.folder / 'runs-archive.json'
        self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        self.assertNotIn('token', path.read_text())
        archive = json.loads(path.read_text())
        for state in STATES:
            run = archive['runs'][f'run-{state}']
            self.assertEqual(run['status'], state if state in STATES[:4] else 'abandoned')
            self.assertEqual((run['task'], run['output']), ('look é', f'report {state}'))
        self.assertEqual(archive['dispatches'], {'one': {'dispatch_id': 'one', 'phase': 'accepted'}})

        # Somebody may have deleted the original since, so an archive is never replaced.
        first = path.read_bytes()
        self.refuses('there is a runs-archive.json already')
        self.assertEqual(path.read_bytes(), first)

    def test_a_folder_can_be_named_and_the_first_format_is_read_too(self):
        self.saved.update(schema_version=1)
        del self.saved['dispatches']
        other = self.folder.parent / 'other'
        self.folder.rename(other)
        self.folder = other
        self.save()
        done = self.archive(other)
        self.assertEqual(done.stdout, 'runs: 8\nabandoned: 4\nsecrets removed: 16\n')

    def test_a_secret_in_a_text_leaves_no_archive(self):
        self.saved['runs']['run-lost']['output'] = 'it was token-running'
        self.save()
        self.refuses('a decision_token would be left')

    def test_a_text_that_only_names_the_field_is_kept(self):
        run = self.saved['runs']['run-completed']
        run.update(task='Review how decision_token is checked', output='{"decision_token": "..."}')
        self.save()
        self.assertEqual(self.archive().returncode, 0)
        kept = json.loads(self.folder.joinpath('runs-archive.json').read_text())['runs']['run-completed']
        self.assertEqual((kept['task'], kept['output']), (run['task'], run['output']))
        self.assertNotIn('decision_token', kept)

    def test_what_is_not_the_file_of_the_plugin_is_refused(self):
        self.refuses('there is no runs.json')
        for text in ['[]', '{"runs": {"one": "token-1"}}', '{"runs": "token-1', '{}']:
            self.folder.joinpath('runs.json').write_text(text)
            self.refuses('nothing written')


if __name__ == '__main__':
    unittest.main()
