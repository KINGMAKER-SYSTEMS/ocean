#!/usr/bin/env python3
"""Count how much of the owner's work runs in Ocean, day by day.

    python3 ops/ocean_week.py

Adds each finished day to ~/.local/state/ocean/weeks/<year>-<week>.json, because
the rows it is counted from disappear, and prints the days. It only reads saved
chats, usage.db, observatory.db and rooms.db of Ocean and the chats of Claude
Code, Codex and Pi. It opens no login, uses no network, and neither prints nor
saves a text, a title, a folder or a name of the owner's.
"""
import argparse
import bisect
import collections
import contextlib
import datetime
import json
import os
import pathlib
import re
import sqlite3
import sys
import tempfile
import time

FORMAT = 1
OCEAN = 'ocean'
GROUPS = {'owner': "owner's chats", 'jobs': 'factory jobs', 'others': 'others'}

# The clients in which a person types and the flags on their messages, as in
# crates/ocean-core/src/clients.rs. The test compares them.
PEOPLE = {
    'tui': 'TUI', 'acp-zed': 'ACP', 'agentsworld-chat': '?', 'surface-web': 'WEB', 'surface-tauri': 'TAURI',
    'surface-extension': 'BRWSR', 'surface-mobile': 'MOBL', 'surface-canvas': 'CNVS', 'surface-slack': 'SLACK',
    'leo-voice': 'VOX', 'call-voice': '?',
}
PERSON_FLAGS = {*PEOPLE.values(), 'GUI'} - {'?'}
# Names under which both a person and a program write, and chats whose name says nothing.
SHARED = {'factory-console', 'cli'}
RENAMED = 'ocean-daemon-restart'
NAMELESS = {'', RENAMED}

NEW_TOOLS_FILE = pathlib.Path(__file__).resolve().parent.parent / 'docs/new-tools.toml'


def tools_of_ocean(text):
    """The tools from before, and a row for each one that came later."""
    # The Python of a Mac has no reader for TOML. What this file uses of it is also JSON.
    line = re.compile(r'^(\w+) = (\[.*?\]|[^\n]+)$', re.M | re.S)
    head, *rows = [{key: json.loads(value) for key, value in line.findall(part)} for part in text.split('\n[[tool]]\n')]
    return head['before'], rows


OLD_TOOLS, NEW_TOOLS = tools_of_ocean(NEW_TOOLS_FILE.read_text())
# Any other name may be somebody's own tool, or a word that a model made up.
TOOLS = {*OLD_TOOLS, *(row['name'] for row in NEW_TOOLS)}
OTHER_TOOL = '(another tool)'
STARTS_WORK = {'swarm', 'delegate', 'file_issue', 'session_send'}

NOTE = '[Ocean runtime: '
WAKE = '[Ocean woke this chat]'
CONTINUED = '[turn continuation after daemon restart]'
IN_FULL = 'The request below was never saved to the transcript, so it is quoted in full.'
COMPACTED = 'The session was compacted. Below is a summary of the '
# What the voice of a live chat says, and the task that it hands over.
SPOKEN, HANDED_OVER = '[voice handoff]', '[voice planner handoff]'
NOT_TYPED = (WAKE, COMPACTED, SPOKEN, HANDED_OVER, '<environment_context', '<user_instructions', '<cwd>',
             '# AGENTS.md', '<system', 'Caveat:')
FLAG = re.compile(r'(?:\[surface switch: [^\n]*\]\n)?\[([A-Z?]+)\] ')
# What Ocean writes between the flag and the words of a person.
LAYER = re.compile(r'''(?:
    \[session\ goal\]\n.*?\n\[end\ session\ goal\] | \[undone\ changes\]\n.*?\n\[end\ undone\ changes\]
    | \[hook\ context\]\n.*?\n\[end\ hook\ context\]
    | \[Ocean\ looked\ up\ this\ code\ .*?\n\[End\ of\ looked-up\ code\]
    | \[folder-agent\ instructions\]\n.*?\n\[end\ folder-agent\ instructions\] | \[workspace:\ cwd\ [^\n]*\]\n
    | (?:Longhouse\ consult\ \(advisory|Operator\ guidance\ for\ this\ turn:|\#\#\ Browser\ context\nThe\ operator's\ )
      .*?\n\n
)\s*''', re.S | re.X)
FACTORY = re.compile(r'(?:^|[/\\])factory[/\\]worktrees(?:[/\\]|$)')
VERSION = re.compile(r'\d+\.\d+\.\d+(?:-[0-9a-z.]+)?(?:\+(?:[0-9a-f]{7,40}|unknown))?')


class Stop(Exception):
    """Its text is safe to print."""


class Span:
    """Whole days of this computer's clock, one after another."""

    def __init__(self, first, count):
        self.days = [first + datetime.timedelta(days=number) for number in range(count)]
        self.starts = [int(midnight(day) * 1000) for day in self.days]
        self.end = int(midnight(first + datetime.timedelta(days=count)) * 1000)

    def day(self, ms):
        if not isinstance(ms, (int, float)) or not self.starts[0] <= ms < self.end:
            return None
        return self.days[bisect.bisect_right(self.starts, ms) - 1]

    def since(self, ms):
        """The days that began at `ms` or later."""
        return {day for day, start in zip(self.days, self.starts) if ms is not None and start >= ms}

    def touched(self, file):
        """Whether the file may hold rows of these days: nothing is written before it happens."""
        return file.stat().st_mtime * 1000 >= self.starts[0]


def midnight(day):
    return datetime.datetime(day.year, day.month, day.day).timestamp()


def ms_of(text):
    """Of a time in UTC, such as 2026-12-25T10:00:00.123Z. Whole seconds are enough."""
    try:
        return int(datetime.datetime.fromisoformat(text[:19] + '+00:00').timestamp()) * 1000
    except (TypeError, ValueError):
        return None


class Day:
    """`requests` and `events`: whether usage.db and observatory.db have all of this day."""

    def __init__(self, date, requests, events):
        self.requests, self.events = requests, events
        self.versions = []
        self.typed = dict.fromkeys((OCEAN, *APPS), 0)
        self.unclear = self.started = self.unread = 0
        self.groups = {group: self.group() for group in GROUPS}
        self.new_tools = {row['name']: {'offered': 0, 'used': 0} for row in NEW_TOOLS
                          if row['since'] <= date.isoformat()}

    def group(self):
        endings = 0 if self.events else None
        return {'chats': 0, 'turns': 0, 'failed': endings, 'stopped': endings, 'cut_off': endings, 'rounds': 0,
                'fresh': 0, 'cached': 0, 'written': 0, 'output': 0, 'rounds_without_tokens': 0,
                'other_requests': 0 if self.requests else None, 'other_tokens': 0 if self.requests else None,
                'tools': collections.Counter()}

    def offered_to(self, client):
        """The turns in which the agents of `client` were offered each new tool, and used it."""
        return {row['name']: self.new_tools[row['name']] for row in NEW_TOOLS
                if row['name'] in self.new_tools and client in row['clients']}

    def record(self):
        return {
            'versions': self.versions,
            'requests_from': 'usage.db' if self.requests else 'chats',
            'turns_from': 'observatory.db' if self.events else 'chats',
            'typed': self.typed, 'unclear': self.unclear, 'started': self.started, 'unread': self.unread,
            'groups': {name: {**group, 'tools': dict(sorted(group['tools'].items()))}
                       for name, group in self.groups.items()},
            'new_tools': self.new_tools,
        }


def tool_name(name):
    return name if name in TOOLS else OTHER_TOOL


def database(path, newest):
    """The database, or None without one. Reading must leave no file beside it."""
    if not path.is_file():
        return None
    address = path.resolve().as_uri() + '?mode=ro'
    if not path.with_name(path.name + '-wal').exists():
        address += '&immutable=1'
    rows = sqlite3.connect(address, uri=True, timeout=30)
    rows.row_factory = sqlite3.Row
    if newest is not None and rows.execute('PRAGMA user_version').fetchone()[0] > newest:
        rows.close()
        raise Stop(f'{path.name} is from an Ocean that this script does not know')
    return rows


class Ocean:
    """What one config folder of Ocean says about the days."""

    def __init__(self, folder, span):
        self.folder, self.span = folder, span
        self.group_of, self.client_of = {}, {}
        with contextlib.ExitStack() as open_files:
            def opened(name, newest):
                rows = database(folder / name, newest)
                return rows and open_files.enter_context(contextlib.closing(rows))

            usage, events, rooms = opened('usage.db', 1), opened('observatory.db', 2), opened('rooms.db', None)
            if events and events.execute('PRAGMA user_version').fetchone()[0] < 2:
                events = None  # Its rows have no times yet.
            requests_from = usage and usage.execute('SELECT min(at_ms) FROM requests').fetchone()[0]
            first_event = events and events.execute(
                'SELECT created_at FROM observatory_events ORDER BY cursor LIMIT 1').fetchone()
            # A day in which the rows begin has only a part of its work in them.
            requests, turns = span.since(requests_from), span.since(first_event and ms_of(first_event[0]))
            self.days = {day: Day(day, day in requests, day in turns) for day in span.days}
            self.by_programs = by_programs(rooms) if rooms else {}
            self.count_chats()
            if usage:
                self.count_requests(usage)
            if events:
                self.count_events(events)

    def count_chats(self):
        copies = collections.defaultdict(list)
        for file in [*self.folder.glob('sessions/*.json'), *self.folder.glob('sessions/*/*.json')]:
            if file.is_file() and self.span.touched(file):
                copies[file.stem].append(file)
        for name, files in sorted(copies.items()):
            chats = []
            for file in files:
                try:
                    chat = json.loads(file.read_bytes())
                    chats.append((chat['updated_ms'], len(chat['messages']), file.parent.name, chat))
                except (OSError, ValueError, KeyError, TypeError):
                    unread(file, self.span, self.days)
            if chats:
                # The copy that Ocean itself would open.
                chat = max(chats, key=lambda copy: copy[:3])[3]
                try:
                    self.count_chat(name, chat)
                except (KeyError, TypeError, AttributeError):
                    unread(files[0], self.span, self.days)

    def count_chat(self, name, chat):
        client = (chat.get('client_type') or '').strip().split('/')[0]
        rows = [(message, Row(message) if message['role'] == 'user' else None) for message in chat['messages']]
        asked = sum(row.asks for _, row in rows if row)
        is_job = FACTORY.search(chat.get('cwd') or chat.get('workspace_root') or '')
        group = 'jobs' if is_job else group_of_client(client, asked)
        self.group_of[name], self.client_of[name] = group, client
        windows = list(self.by_programs.get(name, ()))
        typed_before, seen, calls, used = 0, set(), {}, set()
        for message, row in rows:
            date = self.span.day(message.get('timestamp'))
            day = self.days.get(date)
            here = day and day.groups[group]
            if day and not (row and row.is_note):
                seen.add(date)
            if row:
                if day and not day.events and row.flag is not None and not row.resumes:
                    here['turns'] += 1
                    used = set()
                    for numbers in day.offered_to(client).values():
                        numbers['offered'] += 1
                if is_job or not row.asks or row.is_from(windows, message.get('timestamp', 0)):
                    continue
                writer = row.writer(client)
                typed_before += writer == 'person'
                if day:
                    day.typed[OCEAN] += writer == 'person'
                    day.unclear += writer == 'unclear'
            elif message['role'] == 'assistant':
                calls = {}
                if day and not day.requests:
                    add_round(here, message.get('usage') or {})
                for part in message['content']:
                    if part['type'] != 'toolCall':
                        continue
                    tool, given = target(part)
                    if day and not day.events:
                        here['tools'][tool_name(tool)] += 1
                        if tool not in used and (numbers := day.offered_to(client).get(tool)):
                            used.add(tool)
                            numbers['used'] += 1
                    # With `reply_to`, session_send answers a helper that is already at work.
                    if tool.split('__')[-1] in STARTS_WORK and not given.get('reply_to') and typed_before:
                        calls[part['id']] = day
            elif message['role'] == 'toolResult':
                started = calls.pop(message['tool_call_id'], None)
                if started and not message['is_error']:
                    started.started += 1
        for date in seen:
            self.days[date].groups[group]['chats'] += 1

    def count_requests(self, usage):
        rows = usage.execute('SELECT * FROM requests WHERE at_ms >= ? AND at_ms < ? AND purpose <> ? ORDER BY at_ms',
                             [self.span.starts[0], self.span.end, 'relay'])
        rounds = set()
        for row in rows:
            group = self.group_of.get(row['session'])
            if not group:
                # The chat is gone, but its requests name the client.
                client = (row['client'] or '').split('/')[0]
                group = group_of_client(client, 0)
                if row['session']:
                    self.group_of[row['session']], self.client_of[row['session']] = group, client
            day = self.days[self.span.day(row['at_ms'])]
            if not day.requests:
                continue
            here = day.groups[group]
            tokens = [row[name] for name in ('fresh', 'cached', 'written', 'output')]
            if row['purpose'] != 'turn':
                here['other_requests'] += 1
                here['other_tokens'] += sum(count or 0 for count in tokens)
                continue
            # A round that moved to another login or model has a row for each of them.
            is_new = (row['turn'], row['round']) not in rounds
            if row['turn']:
                rounds.add((row['turn'], row['round']))
            here['rounds'] += is_new
            here['rounds_without_tokens'] += tokens[0] is None
            for name, count in zip(('fresh', 'cached', 'written', 'output'), tokens):
                here[name] += count or 0

    def count_events(self, events):
        def rows(condition, *values):
            query = f'SELECT kind, created_at, envelope_json FROM observatory_events WHERE {condition} ORDER BY cursor'
            for row in events.execute(query, values):
                event = json.loads(row['envelope_json'])
                yield row['kind'], ms_of(row['created_at']), event['topology'], event['payload'].get('data') or {}

        begins = time.strftime('%Y-%m-%dT%H:%M:%S', time.gmtime(self.span.starts[0] / 1000))
        turns, used = set(), set()
        for kind, at_ms, topology, data in rows(
                "kind = 'execution_admitted' OR created_at >= ? AND kind IN ('execution_finished',"
                " 'execution_phase_changed', 'tool_started')", begins):
            turn, session = topology['execution_id'], topology['session_id']
            # A turn that a restart resumed is admitted again, maybe on the next day.
            is_new = turn not in turns
            if kind == 'execution_admitted':
                turns.add(turn)
            day = self.days.get(self.span.day(at_ms))
            if not day or not day.events:
                continue
            if kind == 'execution_phase_changed':
                # Ocean closes what a restart cut off. Only the row of the turn knows its chat.
                node = events.execute('SELECT session_id, turn_id FROM execution_nodes WHERE execution_id = ?',
                                      [turn]).fetchone()
                if data.get('to_phase') != 'canceled' or not node or not node['turn_id']:
                    continue
                session = node['session_id']
            here = day.groups[self.group_of.get(session, 'others')]
            offered = day.offered_to(self.client_of.get(session))
            if kind == 'tool_started':
                tool = data['tool_name']
                here['tools'][tool_name(tool)] += 1
                if tool in offered and (turn, tool) not in used:
                    used.add((turn, tool))
                    offered[tool]['used'] += 1
            elif kind == 'execution_phase_changed' or data.get('error_classification') == 'turn_abandoned':
                here['cut_off'] += 1
            elif kind == 'execution_finished':
                here['failed'] += data['phase'] == 'error'
                here['stopped'] += data['phase'] == 'canceled'
            elif topology['turn_id'] and is_new:
                here['turns'] += 1
                for numbers in offered.values():
                    numbers['offered'] += 1
        for _, at_ms, _, data in rows("kind = 'daemon_started'"):
            version = data['version'] if VERSION.fullmatch(data['version']) else 'unknown'
            for day, start in zip(self.span.days, self.span.starts):
                versions = self.days[day].versions
                if at_ms < start:
                    versions[:] = [version]
                elif self.span.day(at_ms) == day and version not in versions:
                    versions.append(version)


class Row:
    """A saved message of the role `user`: who began it, and whether it asks for something."""

    def __init__(self, message):
        parts = [part['text'] for part in message['content'] if part['type'] == 'text']
        text = '\n'.join(parts).lstrip()
        self.is_note = len(message['content']) == 1 and text.startswith(NOTE) and text.endswith(']')
        flag = FLAG.match(text)
        known = flag and (flag[1] in PERSON_FLAGS or flag[1] in ('?', 'CLI'))
        self.flag = flag[1] if known else None
        words = text[flag.end():] if known else text
        while layer := LAYER.match(words):
            words = words[layer.end():]
        shows = any(part['type'] == 'image' for part in message['content'])
        self.resumes = words.startswith(CONTINUED) and IN_FULL not in words
        self.asks = (not self.is_note and bool(words.strip() or shows) and not words.startswith(NOT_TYPED)
                     and not self.resumes)

    def is_from(self, windows, at_ms):
        """Whether a program sent it. The first message in the time of a program's turn began it, also when it
        has no flag because the turn ended before a model was asked."""
        for window in windows:
            if window[0] <= at_ms <= window[1]:
                windows.remove(window)
                return True
        return False

    def writer(self, client):
        if self.flag in PERSON_FLAGS:
            return 'person'
        # Without a flag it was sent into a running turn. `?` is the flag of every client that has none of its own.
        if client in PEOPLE and (self.flag is None or PEOPLE[client] == self.flag):
            return 'person'
        is_known_program = client not in PEOPLE and client not in SHARED and client not in NAMELESS
        return None if is_known_program else 'unclear'


def group_of_client(client, asked):
    """Whose chat it is, by the rules of `ocean_core::classify_session` outside a factory folder."""
    if client == 'factory':
        return 'jobs'
    is_owners = client in PEOPLE or client in ('cli', RENAMED) or client in NAMELESS and asked >= 2
    return 'owner' if is_owners else 'others'


def by_programs(rooms):
    """For each chat the times in which a turn ran that a program or another chat had sent."""
    windows = collections.defaultdict(list)
    if rooms.execute("SELECT 1 FROM sqlite_master WHERE name = 'session_messages'").fetchone():
        for row in rooms.execute('SELECT * FROM session_messages WHERE started_ms IS NOT NULL ORDER BY started_ms'):
            row = dict(row)
            if row.get('kind', 'task') != 'task':
                continue
            client = row['from_label'].split('/')[0] or 'unknown'
            # What Ocean itself goes on with. Its words never count as typed, or are the owner's own, so its time
            # could only take what the owner typed.
            if client in ('ocean-wake', RENAMED):
                continue
            if row.get('from_session') or client not in {*PEOPLE, *SHARED, 'unknown', 'headless'}:
                # A resumed turn began again without a new message.
                begins = row['created_ms'] if row['attempt'] > 1 else row['started_ms']
                windows[row['to_session']].append((begins, row['finished_ms'] or float('inf')))
    return windows


def target(call):
    """The tool that a call is for, and its arguments."""
    name, given = call['name'], call.get('arguments')
    if name == 'call_tool' and isinstance(given, dict):
        name, given = given.get('name'), given.get('arguments')
    if isinstance(given, str):
        try:
            given = json.loads(given)
        except ValueError:
            given = None
    return name if isinstance(name, str) else '', given if isinstance(given, dict) else {}


def add_round(group, usage):
    """The numbers of a saved answer, with each token counted once as in usage.db."""
    fresh, cached, written, output = (usage.get(name, 0) for name in ('input', 'cache_read', 'cache_write', 'output'))
    if usage.get('total_tokens') != fresh + cached + written + output:
        fresh = max(fresh - cached - written, 0)
    group['rounds'] += 1
    group['rounds_without_tokens'] += not fresh + cached + written + output
    for name, count in (('fresh', fresh), ('cached', cached), ('written', written), ('output', output)):
        group[name] += count


def unread(file, span, days):
    changed = file.stat().st_mtime * 1000
    for day, start in zip(span.days, span.starts):
        days[day].unread += start <= changed


def count_apps(home, span, days):
    for app, (files, words, typed) in APPS.items():
        # Chats that go on in a new file take their messages along.
        seen = set()
        for file in sorted(file for pattern in files for file in home.glob(pattern)):
            if file.suffix not in ('.jsonl', '.zst') or not file.is_file() or not span.touched(file):
                continue
            try:
                for date, number in collections.Counter(typed(rows_of(file, words), span, seen)).items():
                    if date:
                        days[date].typed[app] += number
            except (OSError, AttributeError, KeyError, TypeError, ValueError):
                unread(file, span, days)


def rows_of(file, words):
    """The rows of a file that have one of `words` in them."""
    if file.suffix == '.zst':
        raise ValueError('Codex packs old files, and Python cannot unpack them')
    found = []
    with file.open('rb') as lines:
        for line in lines:
            if any(word in line for word in words):
                with contextlib.suppress(ValueError):  # Such as one that is being written.
                    found.append(json.loads(line))
    return found


# Each of these gives the day of every message that a person typed, or None for another day.


def typed_in_claude_code(rows, span, seen):
    for row in rows:
        if row.get('uuid') not in seen and not FACTORY.search(row.get('cwd') or '') and is_typed_in_claude_code(row):
            seen.add(row.get('uuid'))
            yield span.day(ms_of(row.get('timestamp')))


CLAUDE_OUTPUT = re.compile(r'\s*(?:<(?:task-notification|local-command-(?:stdout|stderr|caveat)|bash-(?:stdout|stderr)'
                           r'|teammate-message|cross-session-message|agent-message|system-reminder)\b'
                           r'|\[Request interrupted by user)')


def is_typed_in_claude_code(row):
    if row.get('isMeta') or row.get('isSidechain') or row.get('entrypoint') == 'sdk-cli':
        return False
    if row.get('type') == 'attachment':
        # Typed while the agent was at work, and read between two of its steps.
        message = row.get('attachment') or {}
        if message.get('type') != 'queued_command' or message.get('commandMode', 'prompt') != 'prompt':
            return False
        origin, content = message.get('origin') or row.get('origin'), message.get('prompt')
    elif row.get('type') == 'user':
        origin, content = row.get('origin'), (row.get('message') or {}).get('content')
    else:
        return False
    if isinstance(origin, dict):
        return origin.get('kind') == 'human'
    if row.get('isCompactSummary') or not content:
        return False
    parts = content if isinstance(content, list) else [{'type': 'text', 'text': content}]
    text = ''.join(part['text'] for part in parts if part.get('type') == 'text')
    return all(part.get('type') != 'tool_result' for part in parts) and not CLAUDE_OUTPUT.match(text)


def typed_in_codex(rows, span, seen):
    about = next((row['payload'] for row in rows if row.get('type') == 'session_meta'), {})
    source = about.get('source')
    # A source with parts is the chat of a helper; `exec` and `mcp` are runs of a program.
    if (isinstance(source, dict) or source in ('exec', 'mcp') or about.get('thread_source') == 'subagent'
            or FACTORY.search(about.get('cwd') or '')):
        return
    events = [(span.day(ms_of(row.get('timestamp'))), row['payload']) for row in rows if row.get('type') == 'event_msg']
    items = [(day, event['item'].get('id')) for day, event in events
             if event.get('type') == 'item_completed' and event['item'].get('type') == 'UserMessage']
    for day, name in items:
        if name not in seen:
            seen.add(name)
            yield day
    # A version may write a message in both ways.
    days_of_items = {day for day, _ in items}
    for day, event in events:
        if event.get('type') == 'user_message' and day not in days_of_items:
            yield day


def typed_in_pi(rows, span, seen):
    about = next((row for row in rows if row.get('type') == 'session'), {})
    if FACTORY.search(about.get('cwd') or ''):
        return
    for row in rows:
        name = (row.get('id'), row.get('timestamp'))
        if row.get('type') != 'message' or row['message'].get('role') != 'user' or name in seen:
            continue
        # Oh My Pi says so of what it writes itself.
        if row['message'].get('attribution') != 'agent':
            seen.add(name)
            yield span.day(ms_of(row.get('timestamp')))


APPS = {
    'claude_code': (['.claude/projects/**/*.jsonl'], (b'"user"', b'"queued_command"'), typed_in_claude_code),
    'codex': (['.codex/sessions/**/*.jsonl*', '.codex/archived_sessions/**/*.jsonl*'],
              (b'"session_meta"', b'"UserMessage"', b'"user_message"'), typed_in_codex),
    # Oh My Pi keeps the chats of its helpers in a folder below the chat.
    'pi': (['.pi/agent/sessions/*/*.jsonl', '.omp/agent/sessions/*/*.jsonl'], (b'"session"', b'"user"'), typed_in_pi),
}


def count(home, ocean, span):
    days = Ocean(ocean, span).days
    count_apps(home, span, days)
    return days


def week_file(folder, day):
    year, week, _ = day.isocalendar()
    return folder / f'{year}-{week:02}.json'


def saved(folder, days):
    """The days that are already in the files."""
    found = {}
    for file in sorted({week_file(folder, day) for day in days}):
        if file.exists():
            week = json.loads(file.read_bytes())
            if week['format'] != FORMAT:
                raise Stop(f'{file.name} is from another version of this script')
            found.update(week['days'])
    return found


def save(folder, records):
    folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    for file in sorted({week_file(folder, day) for day in records}):
        week = json.loads(file.read_bytes()) if file.exists() else {'format': FORMAT, 'days': {}}
        for day, record in records.items():
            if week_file(folder, day) == file:
                week['days'].setdefault(day.isoformat(), record)
        week['days'] = dict(sorted(week['days'].items()))
        # `mkstemp` makes a file that only its owner can read.
        handle, new = tempfile.mkstemp(dir=folder, prefix='.new-')
        try:
            with os.fdopen(handle, 'w') as text:
                json.dump(week, text, indent=1)
                text.flush()
                os.fsync(text.fileno())
            os.replace(new, file)
        except BaseException:
            os.unlink(new)
            raise


def add_missing(home, ocean, folder, wanted):
    """Counts the days that no file has. A saved day stays as it is, because its rows may be gone."""
    known = saved(folder, wanted)
    missing = [day for day in wanted if day.isoformat() not in known]
    if not missing:
        return known
    if not (ocean / 'sessions').is_dir():
        raise Stop('there are no chats of Ocean in its config folder')
    counted = count(home, ocean, Span(missing[0], (missing[-1] - missing[0]).days + 1))
    records = {day: counted[day].record() for day in missing}
    day_before = missing[0] - datetime.timedelta(days=1)
    before = saved(folder, [day_before]).get(day_before.isoformat())
    for day in missing:
        # A start that is over a week ago is no longer in observatory.db.
        if not records[day]['versions'] and records[day]['turns_from'] == 'observatory.db' and before:
            records[day]['versions'] = before['versions'][-1:]
        before = records[day]
    save(folder, records)
    return {**known, **{day.isoformat(): record for day, record in records.items()}}


ROWS = [
    ('chats, once a day', lambda it: it['chats']),
    ('turns', lambda it: it['turns']),
    ('  failed', lambda it: it['failed']),
    ('  stopped by somebody', lambda it: it['stopped']),
    ('  cut off by a restart', lambda it: it['cut_off']),
    ('rounds', lambda it: it['rounds']),
    ('  requests that say no tokens', lambda it: it['rounds_without_tokens']),
    ('tokens in', lambda it: it['fresh'] + it['written']),
    ('tokens in from the cache', lambda it: it['cached']),
    ('tokens out', lambda it: it['output']),
    ('other requests, such as titles', lambda it: it['other_requests']),
    ('  their tokens', lambda it: it['other_tokens']),
]


def about_new_tools(days, folder):
    """A line for each new tool: how often it was offered and used, and what to do when that was too little."""
    def uses(day, name):
        return sum(group['tools'].get(name, 0) for group in day['groups'].values())

    last = datetime.date.fromisoformat(max(days))
    month = [last - datetime.timedelta(days=number) for number in range(28)]
    known = saved(folder, month)

    def weeks_below(name, expected):
        """How many of the last weeks, the newest first, had fewer uses than expected."""
        for weeks in range(4):
            week = [known.get(day.isoformat(), {}) for day in month[7 * weeks:][:7]]
            if not all(name in day.get('new_tools', {}) for day in week):
                return weeks
            if not any(day['new_tools'][name]['offered'] for day in week) or sum(
                    uses(day, name) for day in week) >= expected:
                return weeks
        return 4

    for row in NEW_TOOLS:
        name, expected = row['name'], row['uses_per_week']
        counted = [day for day in days.values() if name in day.get('new_tools', {})]
        if not counted:
            continue
        offered, used = (sum(day['new_tools'][name][what] for day in counted) for what in ('offered', 'used'))
        line = (f'{name}: offered in {offered:,} turns, used in {used:,}. '
                f'{sum(uses(day, name) for day in counted):,} uses, and {expected:,} a week are expected.')
        weeks = weeks_below(name, expected)
        if weeks >= 2:
            line += f' {weeks} weeks below: ' + (
                'remove it.' if weeks == 4 else 'change its description or its place, once.')
        yield line


def report(days, folder):
    if not days:
        return 'no finished day'

    def line(name, values):
        return f'{name:<34}' + ''.join(f'{value:>15}' for value in values)

    def total(group, value):
        known = [number for day in days.values() if (number := value(day['groups'][group])) is not None]
        return f'{sum(known):,}' if known else '-'

    def share(typed):
        return f'{100 * typed[OCEAN] / sum(typed.values()):.0f}%' if any(typed.values()) else '-'

    out = [f'{"typed by the owner":<20}{"Ocean":>7}{"share":>7}{"Claude Code":>13}{"Codex":>7}{"Pi":>5}'
           f'{"unclear":>9}{"work started":>14}  version']
    for name, day in days.items():
        typed = day['typed']
        out.append(f'{name:<20}{typed[OCEAN]:>7}{share(typed):>7}{typed["claude_code"]:>13}{typed["codex"]:>7}'
                   f'{typed["pi"]:>5}{day["unclear"]:>9}{day["started"]:>14}  {", ".join(day["versions"]) or "-"}')
    out += ['', line(f'{len(days)} days', GROUPS.values())]
    out += [line(name, [total(group, value) for group in GROUPS]) for name, value in ROWS]
    tools = collections.Counter()
    for day in days.values():
        for group in day['groups'].values():
            tools.update(group['tools'])
    out += ['', line('uses of each tool', GROUPS.values())]
    out += [line(tool, [total(group, lambda it, tool=tool: it['tools'].get(tool, 0)) for group in GROUPS])
            for tool, _ in sorted(tools.items(), key=lambda item: (-item[1], item[0]))]
    if new := list(about_new_tools(days, folder)):
        out += ['', 'new tools', *new]
    out += ['', 'unclear: AgentsWorld under its older name, and `ocean` with one command. A person or a program.',
            'Chats in the cloud are not on this computer, so they are not here.']
    for number, text in (
            (sum(day['turns_from'] == 'chats' for day in days.values()),
             'Days from the saved chats alone, which do not say how a turn ended'),
            (sum(day['requests_from'] == 'chats' for day in days.values()),
             'Days without all rows in usage.db, so the tokens are from the saved chats'),
            (sum(day['unread'] for day in days.values()), 'Files that could not be read, once a day')):
        if number:
            out.append(f'{text}: {number}.')
    return '\n'.join(out)


def config_folder(home):
    """Where the daemon looks, too. The environment does not count for the home of somebody else."""
    if home:
        return home / '.config/ocean-rs'
    if given := os.environ.get('OCEAN_CONFIG_DIR'):
        return pathlib.Path(given)
    return pathlib.Path(os.environ.get('XDG_CONFIG_HOME') or pathlib.Path.home() / '.config') / 'ocean-rs'


def main(arguments, today=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--home', type=pathlib.Path, help='another home folder')
    parser.add_argument('--ocean', type=pathlib.Path, help='the config folder of Ocean')
    parser.add_argument('--weeks', type=pathlib.Path, help='the folder of the saved numbers')
    parser.add_argument('--from', dest='first', type=datetime.date.fromisoformat,
                        help='the first day, such as 2026-12-25; without it, the last days that are over')
    parser.add_argument('--days', type=int, default=7, help='how many days')
    given = parser.parse_args(arguments)
    today = today or datetime.date.today()
    first = given.first or today - datetime.timedelta(days=given.days)
    wanted = [day for number in range(given.days) if (day := first + datetime.timedelta(days=number)) < today]
    try:
        home = given.home or pathlib.Path.home()
        weeks = given.weeks or home / '.local/state/ocean/weeks'
        known = add_missing(home, given.ocean or config_folder(given.home), weeks, wanted)
        print(report({day.isoformat(): known[day.isoformat()] for day in wanted}, weeks))
    except Stop as reason:
        sys.exit(f'stopped: {reason}')
    except Exception as error:  # Its text could name a path or a chat.
        sys.exit(f'stopped: {type(error).__name__}')


if __name__ == '__main__':
    main(sys.argv[1:])
