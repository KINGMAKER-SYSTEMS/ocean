import contextlib
import io
import json
import os
import pathlib
import subprocess
import tempfile
import unittest

import rule_count

DAY = 1_700_000_000  # 2023-11-14 22:13:20 UTC
EVENT = 'time: [10:00]\nagent: [x]\nworktree: b\ntype: [docs]\narea: [docs]\n\nText.\n'
ROOT = '/work/secret-project'


class Fixture(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.repo = pathlib.Path(folder.name, 'repo')
        self.sessions = pathlib.Path(folder.name, 'sessions')
        self.repo.mkdir()
        self.sessions.joinpath('bucket').mkdir(parents=True)
        self.git('init', '-q', '-b', 'main')
        self.commit(0, 'start', {
            'AGENTS.md': 'root', 'platform/ocean-os/crates/AGENTS.md': '| `alpha` |\n',
            'platform/ocean-os/crates/alpha/AGENTS.md': 'alpha', 'events/old.md': EVENT,
            '.github/run-script-tests.py': 'test_listed.py',
        })

    def git(self, *command, time=0):
        date = f'{DAY + time} +0000'
        environment = {'PATH': os.environ['PATH'], 'HOME': str(self.repo), 'GIT_CONFIG_NOSYSTEM': '1',
                       'GIT_AUTHOR_DATE': date, 'GIT_COMMITTER_DATE': date}
        identity = ['-c', 'user.name=t', '-c', 'user.email=t@example.com']
        done = subprocess.run(['git', *identity, *command], cwd=self.repo, env=environment, check=True,
                              capture_output=True, text=True, timeout=60)
        return done.stdout.strip()

    def commit(self, time, message, files):
        for path, text in files.items():
            self.repo.joinpath(path).parent.mkdir(parents=True, exist_ok=True)
            self.repo.joinpath(path).write_text(text)
        self.git('add', '-A')
        self.git('commit', '-q', '-m', message, time=time)

    def chat(self, name, days, rows, cwd=ROOT, **other):
        messages = []
        for number, row in enumerate(rows):
            stamp = {'timestamp': (DAY + days * 86_400 + number) * 1000}
            if isinstance(row, str):
                messages.append({'role': 'user', 'content': [{'type': 'text', 'text': row}], **stamp})
                continue
            tool, arguments, *failed = row
            call = {'type': 'toolCall', 'id': 'same', 'name': tool, 'arguments': arguments}
            result = {'type': 'text', 'text': 'secret words'}
            messages += [{'role': 'assistant', 'content': [call], **stamp},
                         {'role': 'toolResult', 'tool_call_id': 'same', 'tool_name': tool,
                          'content': [result], 'is_error': bool(failed), **stamp}]
        chat = {'git_commit': self.git('rev-parse', '--short', 'HEAD'), 'workspace_root': ROOT, 'cwd': cwd,
                'messages': messages, **other}
        self.sessions.joinpath('bucket', f'{name}.json').write_text(json.dumps(chat))

    def report(self):
        day = rule_count.datetime.datetime.fromtimestamp(DAY)
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            rule_count.main(['--sessions', str(self.sessions), '--repo', str(self.repo), '--ref', 'main',
                             '--day', day.isoformat()])
        return output.getvalue()

    def numbers(self, name):
        line = next(line for line in self.report().splitlines() if line.strip().startswith(name))
        return line[46:].replace(' / ', '/').split()


class RuleCountTest(Fixture):
    def test_a_folders_rules_count_as_seen_when_the_agent_had_them(self):
        store = 'platform/ocean-os/crates/alpha/src/store.rs'
        write = ('write', {'path': store})
        note = '[Ocean runtime: 3 more rounds.\n%s]'
        path = 'platform/ocean-os/crates/%sAGENTS.md'
        told = note % f'Rules of this project, from {path % "alpha/"}:\n> x\n{path % ""} has rules for this folder; x\n'
        self.chat('never', -1, ['go', write, write])
        self.chat('read-one', 1, ['go', ('read', {'path': f'{ROOT}/{path % "alpha/"}'}), write])
        self.chat('shell', 1, ['go', ('bash', {'command': 'cd platform/ocean-os/crates/alpha && cat AGENTS.md'}), write])
        self.chat('told', 1, ['go', write, told, write])
        self.chat('started-there', 1, ['go', ('call_tool', {'name': 'edit', 'arguments': '{"path": "store.rs"}'})],
                  cwd=f'{ROOT}/platform/ocean-os/crates/alpha')
        self.chat('failed', 1, ['go', (*write, 'failed')])
        self.chat('patch', 1, ['go', ('hashline_edit', {'patch': f'[{store}#AB]\nDEL 1\n[/else/x.rs#A]\n'})])
        self.chat('foreign', 1, ['go', write], git_commit='0123456789')
        self.chat('too-old', -20, ['go', write])
        self.assertEqual(self.numbers('chats'), ['1', '6'])
        self.assertEqual(self.numbers('rounds per'), ['200', '150'])
        # The folders `crates` and `alpha` for each chat that wrote there from outside.
        self.assertEqual(self.numbers('changed folders'), ['2', '8'])
        self.assertEqual(self.numbers('never seen'), ['2', '3'])
        self.assertEqual(self.numbers('told by'), ['0', '2'])

    def test_each_rule_counts_where_it_applies(self):
        crate = 'platform/ocean-os/crates/beta/'
        ignored = '#[test]\n#[ignore = "x"]\nfn a() {}\n'
        self.commit(-86_400, 'broken', {
            f'{crate}Cargo.toml': '[package]\nname = "beta"\n', f'{crate}src/lib.rs': ignored,
            f'{crate}test_lost.py': '', 'events/old.md': 'changed'})
        self.commit(86_400, 'kept', {
            'platform/ocean-os/crates/gamma/Cargo.toml': '[package]\npublish.workspace = true\n',
            'platform/ocean-os/crates/AGENTS.md': '| `alpha` | `gamma` |\n', 'test_listed.py': '',
            f'{crate}src/lib.rs': ignored * 2, 'platform/ocean-os/docs/ignored-tests.txt': 'a',
            'events/new.md': EVENT, 'events/short.md': 'Text.'})
        # A moved test is no new one, and an entry alone needs no other.
        self.commit(86_500, 'moved', {f'{crate}src/lib.rs': '', f'{crate}src/a.rs': ignored * 2})
        self.commit(86_600, 'entry', {'events/newer.md': EVENT.replace('time', '- time')})
        document = ('write', {'path': 'platform/ocean-os/docs/a.md'})
        check = ('bash', {'argv': ['cargo', 'xtask', 'docs-check']})
        self.chat('checked', 1, ['go', document, check])
        self.chat('too-early', 1, ['go', check, document])
        self.chat('unchecked', -1, ['go', document])
        self.assertEqual(self.numbers('changes on main'), ['1', '3'])
        expected = [['1/1', '1/2'], ['1/1', '0/2'], ['0/0', '1/3'], ['1/1', '0/1'], ['1/1', '0/1'],
                    ['1/1', '0/1'], ['1/1', '0/1'], ['1/1', '1/2']]
        self.assertEqual([self.numbers(rule) for rule in rule_count.RULES], expected)

    def test_nothing_of_a_chat_is_printed(self):
        self.chat('secret-name', 1, ['secret words', ('write', {'path': 'platform/ocean-os/crates/alpha/secret.rs'})])
        self.sessions.joinpath('bucket', 'secret-broken.json').write_text('{"secret": ')
        self.sessions.joinpath('bucket', 'secret-shape.json').write_text(json.dumps(
            {'git_commit': self.git('rev-parse', 'HEAD'), 'workspace_root': ROOT}))
        report = self.report()
        self.assertNotIn('secret', report)
        self.assertNotIn(str(self.repo), report)
        self.assertIn('could not be read as a chat: 2', report)
        with self.assertRaises(SystemExit) as stopped:
            rule_count.main(['--sessions', str(self.sessions), '--repo', '/secret', '--day', '2023-11-14'])
        self.assertEqual(str(stopped.exception), 'stopped: CalledProcessError')


if __name__ == '__main__':
    unittest.main()
