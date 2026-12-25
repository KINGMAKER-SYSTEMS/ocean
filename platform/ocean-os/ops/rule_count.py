#!/usr/bin/env python3
"""Count how often agents miss the rules of this repository, before and after a day.

    python3 ops/rule_count.py --sessions <config folder>/sessions --repo . --day 2026-12-25

Reads saved chats and the history of Git, changes nothing, and prints numbers
only: never a name, a path or a word of a chat. A chat counts when it began at a
commit that the repository has. An edit made with a shell command is not seen.
"""
import argparse
import datetime
import json
import pathlib
import posixpath
import re
import subprocess
import sys

DAY_MS = 24 * 60 * 60 * 1000
OS = 'platform/ocean-os/'
NOTE = '[Ocean runtime: '
SCRIPT_TEST = re.compile(r'(?:test[-_].+|.+[-_.]test)\.(?:py|sh|mjs|cjs|js|ts)')
ROWS = [
    'chats',
    'rounds per 100 requests',
    'changed folders with rules',
    '  never seen by the agent',
    '  told by a note',
    'changes on main',
]
RULES = [
    'a new entry in events/',
    'old entries stay as they are',
    'an entry has its five fields',
    'a new package has a row in crates/AGENTS.md',
    'a new package cannot be published',
    'a new ignored test is in the list',
    'a new script test is in the list',
    'docs-check after a changed document',
]


class Repository:
    def __init__(self, folder):
        self.folder = folder
        self.rules = {}

    def git(self, *command):
        done = subprocess.run(['git', '-C', self.folder, '-c', 'core.quotePath=false', *command],
                              stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, check=True)
        return done.stdout.decode(errors='replace')

    def text(self, commit, path):
        try:
            return self.git('show', f'{commit}:{path}')
        except subprocess.CalledProcessError:
            return ''

    def rules_at(self, commit):
        """The folders below the root that have an AGENTS.md; None for a foreign commit."""
        if commit not in self.rules:
            try:
                paths = self.git('ls-tree', '-r', '-z', '--name-only', f'{commit}^{{commit}}').split('\0')
                folders = {posixpath.dirname(p) for p in paths if posixpath.basename(p) == 'AGENTS.md'}
                self.rules[commit] = folders - {''}
            except subprocess.CalledProcessError:
                self.rules[commit] = None
        return self.rules[commit]


def calls(messages):
    """Each successful call as time, tool, arguments and the text of its result."""
    waiting = {}
    for message in messages:
        if message['role'] == 'assistant':
            for part in message['content']:
                if part['type'] == 'toolCall':
                    name, given = part['name'], part.get('arguments') or {}
                    if name == 'call_tool' and isinstance(given, dict):
                        name, given = given.get('name'), given.get('arguments') or {}
                    if isinstance(given, str):
                        try:
                            given = json.loads(given)
                        except ValueError:
                            given = {}
                    waiting[part['id']] = (name, given if isinstance(given, dict) else {})
        elif message['role'] == 'toolResult':
            call = waiting.pop(message['tool_call_id'], None)
            if call and not message['is_error']:
                yield message.get('timestamp', 0), *call, text_of(message)


def text_of(message):
    return ''.join(part['text'] for part in message['content'] if part['type'] == 'text')


def written(tool, given, result):
    if tool in ('write', 'edit'):
        return [str(given.get('path', ''))]
    if tool == 'hashline_edit':
        return re.findall(r'^\[(.+)#[^#\]]*\]\s*$', str(given.get('patch', '')), re.M)
    if tool == 'ast_edit_apply':
        return re.findall(r'"path"\s*:\s*"([^"]+)"', result)
    return []


def count_chat(chat, repository, columns, start):
    """Adds one chat to the columns of the two periods."""
    folders = repository.rules_at(chat['git_commit'])
    if folders is None:
        return
    root = chat['workspace_root']
    cwd = posixpath.relpath(chat.get('cwd') or root, root)

    def inside(path):
        path = posixpath.relpath(posixpath.join(root, cwd, path), root)
        return None if path.startswith('..') else path

    def column(time):
        place = (time - start) // (columns[0]['days'] * DAY_MS)
        return columns[place] if place in (0, 1) else None

    def above(path, folder):
        return path == folder or path.startswith(folder + '/')

    seen, told, changed, documents, checks, periods = set(), set(), {}, [], [], set()
    for message in chat['messages']:
        period = column(message.get('timestamp', 0))
        text = text_of(message) if message['role'] == 'user' else ''
        if text.startswith(NOTE):
            lines = text.removeprefix(NOTE).splitlines()
            for folder in folders:
                starts = (f'Rules of this project, from {folder}/AGENTS.md:',
                          f'{folder}/AGENTS.md has rules for this folder;')
                if any(line.startswith(starts) for line in lines):
                    told.add(folder)
        elif period:
            periods.add(id(period))
            period['requests'] += message['role'] == 'user'
            period['rounds'] += message['role'] == 'assistant'
    for time, tool, given, result in calls(chat['messages']):
        for path in filter(None, map(inside, written(tool, given, result))):
            for folder in folders:
                if above(path, folder) and not above(cwd, folder):
                    changed.setdefault(folder, time)
            if path.startswith(OS) and path.endswith('.md'):
                documents.append(time)
        path = inside(str(given.get('path', '')))
        if path and posixpath.basename(path) == 'AGENTS.md':
            seen.add(posixpath.dirname(path))
        command = ' '.join([str(given.get('command', '')), *map(str, given.get('argv') or [])])
        if 'docs-check' in command:
            checks.append(time)
        if 'AGENTS.md' in command:
            seen |= {folder for folder in folders if folder in command}
    for period in columns:
        period['chats'] += id(period) in periods
    for folder, time in changed.items():
        if period := column(time):
            period['folders'] += 1
            period['unseen'] += folder not in seen and folder not in told
            period['told'] += folder in told
    if documents and (period := column(documents[0])):
        period['rules'][7].append(any(time >= documents[0] for time in checks))


def count_change(repository, commit, rules):
    """Adds one change of main: for each rule that applies, whether it was kept."""
    fields = repository.git('diff', '--name-status', '--no-renames', '-z', f'{commit}^1', commit).split('\0')
    status = dict(zip(fields[1::2], fields[::2]))
    added = [path for path, how in status.items() if how == 'A']
    entries = [path for path in added if path.startswith('events/')]
    old = [path for path in status if re.fullmatch(r'events/.*|events\.md', path) and path not in entries]
    if any(not path.startswith('events/') for path in status):
        rules[0].append(bool(entries))
    if entries or old:
        rules[1].append(not old)
    for path in entries:
        text = repository.text(commit, path)
        rules[2].append(all(re.search(rf'^(- )?{field}:', text, re.M)
                            for field in ('time', 'agent', 'worktree', 'type', 'area')))
    index = OS + 'crates/AGENTS.md'
    for path in added:
        package = re.fullmatch(OS + r'crates/([^/]+)/Cargo\.toml', path)
        if package:
            rules[3].append(f'`{package[1]}`' in repository.text(commit, index))
            manifest = repository.text(commit, path).replace(' ', '')
            rules[4].append(bool(re.search(r'^publish(=false|\.workspace=true|=\{workspace=true\})',
                                           manifest, re.M)))
        if SCRIPT_TEST.fullmatch(posixpath.basename(path)):
            listed = repository.text(commit, '.github/run-script-tests.py')
            rules[6].append(posixpath.basename(path) in listed)
    code = repository.git('diff', '--no-renames', '-U0', f'{commit}^1', commit, '--', f'{OS}*.rs')
    # A test that moved is no new one.
    if len(re.findall(r'^\+\s*#\[ignore', code, re.M)) > len(re.findall(r'^-\s*#\[ignore', code, re.M)):
        rules[5].append(OS + 'docs/ignored-tests.txt' in status)


def count(sessions, repository, ref, day, days):
    start = int(day.timestamp() * 1000) - days * DAY_MS
    columns = [{'days': days, 'chats': 0, 'requests': 0, 'rounds': 0, 'folders': 0, 'unseen': 0, 'told': 0,
                'changes': 0, 'rules': [[] for _ in RULES]} for _ in range(2)]
    unread = 0
    for file in sorted(pathlib.Path(sessions).rglob('*.json')):
        try:
            chat = json.loads(file.read_text())
            if re.fullmatch('[0-9a-f]{7,64}', chat.get('git_commit') or '') and chat.get('workspace_root'):
                count_chat(chat, repository, columns, start)
        except (OSError, ValueError, KeyError, TypeError, AttributeError):
            unread += 1
    for line in repository.git('log', '--first-parent', '--format=%H %ct %P', ref).splitlines():
        commit, time, *parents = line.split()
        place = (int(time) * 1000 - start) // (days * DAY_MS)
        if place in (0, 1) and parents:
            columns[place]['changes'] += 1
            count_change(repository, commit, columns[place]['rules'])
    return columns, unread


def report(columns, unread):
    def row(name, values):
        return f'{name:<46}' + ''.join(f'{value:>14}' for value in values)

    numbers = [(column['chats'], round(100 * column['rounds'] / max(column['requests'], 1)), column['folders'],
                column['unseen'], column['told'], column['changes']) for column in columns]
    lines = [row('', ('before', 'after'))]
    lines += [row(name, values) for name, values in zip(ROWS, zip(*numbers))]
    lines += ['', row('broken / where the rule applies', ('before', 'after'))]
    for number, name in enumerate(RULES):
        kept = [column['rules'][number] for column in columns]
        lines.append(row(name, [f'{answers.count(False)} / {len(answers)}' for answers in kept]))
    return '\n'.join(lines + ['', f'files that could not be read as a chat: {unread}'])


def main(arguments):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--sessions', required=True, help='folder of the saved chats')
    parser.add_argument('--repo', required=True, help='a checkout of the repository')
    parser.add_argument('--ref', default='origin/main', help='the branch whose changes count')
    parser.add_argument('--day', required=True, type=datetime.datetime.fromisoformat,
                        help='the day that divides before from after, such as 2026-12-25')
    parser.add_argument('--days', type=int, default=14, help='the length of each period')
    given = parser.parse_args(arguments)
    try:
        print(report(*count(given.sessions, Repository(given.repo), given.ref, given.day, given.days)))
    except Exception as error:  # Its text could name a path or a chat.
        sys.exit(f'stopped: {type(error).__name__}')


if __name__ == '__main__':
    main(sys.argv[1:])
