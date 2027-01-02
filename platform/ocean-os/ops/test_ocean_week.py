import contextlib
import datetime
import io
import itertools
import json
import os
import pathlib
import re
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

import ocean_week

HERE = pathlib.Path(__file__).resolve().parent
CRATES = HERE.parent / 'crates'
MONDAY = datetime.date(2026, 12, 21)
TUESDAY = MONDAY + datetime.timedelta(days=1)
WEDNESDAY = MONDAY + datetime.timedelta(days=2)
# None of these may be in the output or in a file.
WORDS, TITLE, FOLDER, TOOL = 'planted words', 'planted-title', '/work/planted-folder', 'planted_tool'
JOB = '/home/x/factory/worktrees/planted-owner/planted-repo/1'


def at(day, hour=12, second=0):
    return int(ocean_week.midnight(day) + hour * 3600 + second) * 1000


def iso(ms):
    return datetime.datetime.fromtimestamp(ms / 1000, datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%S.000Z')


def said(text, ms):
    return {'role': 'user', 'content': [{'type': 'text', 'text': text}], 'timestamp': ms}


def answer(ms, *calls, tokens=(10, 20, 100, 5)):
    fresh, written, cached, output = tokens
    parts = [{'type': 'toolCall', 'id': f'{ms}-{number}', 'name': name, 'arguments': given}
             for number, (name, given) in enumerate(calls)]
    usage = {'input': fresh, 'output': output, 'cache_read': cached, 'cache_write': written,
             'total_tokens': sum(tokens)}
    words = {'type': 'text', 'text': WORDS}
    return [{'role': 'assistant', 'content': [words, *parts], 'usage': usage, 'timestamp': ms}] + [
        {'role': 'toolResult', 'tool_call_id': part['id'], 'tool_name': part['name'], 'content': [words],
         'is_error': 'fails' in part['arguments'], 'timestamp': ms} for part in parts]


def ddl(file, name):
    """The tables as Ocean itself makes them."""
    code = (CRATES / file).read_text()
    return re.search(rf'const {name}: &str = "(.*?)";', code, re.S)[1]


class Fixture(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.home = pathlib.Path(folder.name, 'home')
        self.ocean = self.home / '.config/ocean-rs'
        (self.ocean / 'sessions/bucket').mkdir(parents=True)
        self.names = itertools.count()

    def chat(self, client, *messages, cwd=FOLDER, bucket='bucket', name=None, **other):
        name = name or f'chat-{next(self.names)}'
        rows = [row for part in messages for row in (part if isinstance(part, list) else [part])]
        chat = {'id': name, 'updated_ms': rows[-1]['timestamp'], 'title': TITLE, 'cwd': cwd, 'messages': rows, **other}
        if client is not None:
            chat['client_type'] = client
        self.ocean.joinpath('sessions', bucket).mkdir(exist_ok=True)
        self.ocean.joinpath('sessions', bucket, f'{name}.json').write_text(json.dumps(chat))
        return name

    def database(self, name, schema, *rows, version=0):
        with contextlib.closing(sqlite3.connect(self.ocean / name)) as database, database:
            database.executescript(schema)
            database.execute(f'PRAGMA user_version = {version}')
            for table, row in rows:
                marks = ', '.join('?' * len(row))
                database.execute(f'INSERT INTO {table} ({", ".join(row)}) VALUES ({marks})', list(row.values()))

    def usage(self, *rows, version=1):
        self.database('usage.db', ddl('ocean-store/src/usage.rs', 'SCHEMA'), *(('requests', {
            'purpose': 'turn', 'provider': 'x', 'api': 'x', 'model': 'planted-model', 'total_ms': 1, 'tries': 1, **row,
        }) for row in rows), version=version)

    def events(self, *rows, version=2):
        schema = ddl('ocean-observatory/src/migration.rs', 'SCHEMA_V2').replace('_new ', ' ')
        found, nodes = [], {}
        for number, (ms, kind, turn, session, data) in enumerate(rows, 1):
            lost = kind == 'execution_phase_changed'
            topology = {'execution_id': turn, 'turn_id': '' if lost else turn, 'session_id': '' if lost else session}
            time = iso(ms).replace('.000Z', '.123456789+00:00')
            found.append(('observatory_events', {
                'cursor': number, 'event_id': str(number), 'created_at': time, 'kind': kind,
                'envelope_json': json.dumps({'topology': topology, 'payload': {'kind': kind, 'data': data}}),
            }))
            nodes[turn] = {'execution_id': turn, 'root_execution_id': session, 'turn_id': turn, 'session_id': session,
                           'phase': 'finished', 'created_at': time}
        found += [('execution_nodes', node) for node in nodes.values()]
        self.database('observatory.db', schema, *found, version=version)

    def sent(self, *rows):
        self.database('rooms.db', ddl('ocean-store/src/session_messages.rs', 'SESSION_MESSAGES_DDL'), *((
            'session_messages', {'id': str(next(self.names)), 'body_hash': '', 'state': 'done', 'turn_id': '',
                                 'created_ms': row['started_ms'], **row}) for row in rows))

    def lines(self, path, *rows):
        file = self.home / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(''.join(json.dumps(row, separators=(',', ':')) + '\n' for row in rows))
        return file

    def run_script(self, *arguments, today=TUESDAY, days=1):
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            ocean_week.main(['--home', str(self.home), '--days', str(days), *arguments], today)
        return output.getvalue()

    def day(self, day=MONDAY, **options):
        """The saved numbers of a day, which the run before it adds."""
        self.run_script(**{'today': day + datetime.timedelta(days=1), **options})
        file = ocean_week.week_file(self.home / '.local/state/ocean/weeks', day)
        return json.loads(file.read_text())['days'][day.isoformat()]

    def typed(self):
        return self.day()['typed']


class OceanTest(Fixture):
    def test_each_kind_of_chat_counts_as_what_it_is(self):
        noon = at(MONDAY)
        swarm = ('swarm', {'task': WORDS})
        self.chat('tui', said(f'[TUI] [workspace: cwd {FOLDER}]\n{WORDS}', noon), answer(noon, ('bash', {}), swarm),
                  said(WORDS, noon + 1), said(f'[Ocean runtime: {WORDS}]', noon + 2), answer(noon + 2),
                  said(f'[TUI] [Ocean woke this chat] Job 3 has ended.\n{WORDS}', noon + 3),
                  answer(noon + 3, (TOOL, {})))
        self.chat('factory-console', said(f'[?] {WORDS}', noon), answer(noon, swarm))
        found = ('call_tool', {'name': 'edit', 'arguments': {}})
        self.chat('factory', said(f'[?] {WORDS}', noon), answer(noon, found), cwd=JOB)
        self.chat('tui', said(f'[TUI] {WORDS}', noon), answer(noon, swarm), cwd=JOB)
        self.chat('ocean-helper', said('[?] <session_message kind="task">', noon), answer(noon))
        self.chat('cli', said(f'[CLI] {WORDS}', noon), answer(noon))
        day = self.day()
        self.assertEqual((day['typed']['ocean'], day['unclear'], day['started']), (2, 2, 1))
        owner, jobs, others = (day['groups'][name] for name in ('owner', 'jobs', 'others'))
        self.assertEqual([group['chats'] for group in (owner, jobs, others)], [2, 2, 2])
        self.assertEqual([group['turns'] for group in (owner, jobs, others)], [3, 2, 2])
        self.assertEqual([group['rounds'] for group in (owner, jobs, others)], [4, 2, 2])
        self.assertEqual(owner['tools'], {'(another tool)': 1, 'bash': 1, 'swarm': 1})
        self.assertEqual(jobs['tools'], {'edit': 1, 'swarm': 1})
        self.assertEqual([owner[name] for name in ('fresh', 'cached', 'written', 'output')], [40, 400, 80, 20])
        # The saved chats do not say how a turn ended.
        self.assertEqual((owner['failed'], day['turns_from'], day['requests_from']), (None, 'chats', 'chats'))

    def test_what_a_person_did_not_type_is_not_typed(self):
        noon = at(MONDAY)
        notes = '[session goal]\nGoal: x\n[end session goal]\n\n[hook context]\nx\n[end hook context]\n\n'
        self.chat('tui', said(f'[TUI] {notes}', noon),
                  said('[TUI] [turn continuation after daemon restart] Go on.', noon),
                  said('The session was compacted. Below is a summary of the conversation', noon),
                  said(f'[surface switch: now [WEB] (was [TUI]). Adjust.]\n[WEB] {notes}{WORDS}', noon),
                  {'role': 'user', 'content': [{'type': 'image', 'data': ''}], 'timestamp': noon},
                  said(f'[voice handoff] {WORDS}', noon), said(f'[voice planner handoff]\n\n{WORDS}', noon))
        day = self.day()
        self.assertEqual(day['typed']['ocean'], 2)
        self.assertEqual(day['groups']['owner']['turns'], 2, 'going on after a restart is no new turn')

    def test_a_programs_message_in_a_persons_chat_is_not_typed(self):
        noon = at(MONDAY)
        chat = self.chat('agentsworld-chat', said(f'[?] {WORDS}', noon), said(f'[?] {WORDS}', noon + 5_000),
                         said(WORDS, noon + 6_000), said(f'[?] {WORDS}', noon + 9_000))
        self.sent({'from_label': 'agentsworld-wake', 'to_session': chat, 'started_ms': noon + 4_000,
                   'finished_ms': noon + 7_000},
                  {'from_label': 'agentsworld-chat', 'to_session': chat, 'started_ms': noon + 8_000},
                  {'from_label': 'job', 'kind': 'job', 'to_session': chat, 'started_ms': noon - 1})
        day = self.day()
        self.assertEqual((day['typed']['ocean'], day['unclear']), (3, 0))

    def test_a_programs_message_that_no_model_got_is_not_typed(self):
        noon = at(MONDAY)
        chat = self.chat('agentsworld-chat', said(f'[?] {WORDS}', noon), said(WORDS, noon + 5_000),
                         said(WORDS, noon + 9_000))
        self.sent(*({'from_label': 'agentsworld-wake', 'to_session': chat, 'started_ms': noon + start,
                     'finished_ms': noon + start + 2_000} for start in (4_000, 8_000)))
        self.assertEqual(self.day()['typed']['ocean'], 1)

    def test_what_the_owner_types_into_a_wake_that_waited_is_typed(self):
        noon = at(MONDAY)
        chat = self.chat('tui', said(f'[TUI] {WORDS}', noon),
                         said('[TUI] [Ocean woke this chat] Job 3 has ended.', noon + 5_000), said(WORDS, noon + 6_000))
        self.sent({'from_label': 'ocean-wake', 'to_session': chat, 'started_ms': noon + 4_000,
                   'finished_ms': noon + 7_000})
        self.assertEqual(self.day()['typed']['ocean'], 2)

    def test_what_the_owner_types_after_a_restart_that_waited_is_typed(self):
        noon = at(MONDAY)
        # A request that was not saved before is quoted in full, and is the owner's too.
        for name, rest in (('excerpt', 'The request began so:'), ('full', ocean_week.IN_FULL)):
            chat = self.chat('tui', said(f'[TUI] {WORDS}', noon),
                             said(f'[TUI] {ocean_week.CONTINUED}\n{rest}\n{WORDS}', noon + 5_000),
                             said(WORDS, noon + 6_000), name=name)
            self.sent({'from_label': 'ocean-daemon-restart', 'to_session': chat, 'started_ms': noon + 4_000,
                       'finished_ms': noon + 7_000})
        self.assertEqual(self.day()['typed']['ocean'], 2 + 3)

    def test_a_chat_that_a_restart_renamed_is_the_owners(self):
        noon = at(MONDAY)
        messages = [said(f'[TUI] {WORDS}', noon), said(f'[?] {WORDS}', noon)]
        self.chat('ocean-daemon-restart', *messages)
        self.chat('ocean-daemon-restart', *messages, cwd=JOB)
        day = self.day()
        self.assertEqual((day['typed']['ocean'], day['unclear']), (1, 1))
        self.assertEqual([day['groups'][name]['chats'] for name in ('owner', 'jobs')], [1, 1])

    def test_only_started_work_counts_and_only_after_the_owner_typed(self):
        noon = at(MONDAY)
        calls = [('session_send', {'text': WORDS}), ('session_send', {'text': WORDS, 'reply_to': 'x'}),
                 ('agentsworld__delegate', {}), ('call_tool', {'name': 'file_issue', 'arguments': '{"a": 1}'}),
                 ('swarm', {'fails': 1})]
        self.chat('tui', answer(noon, *calls), said(f'[TUI] {WORDS}', noon + 1), answer(noon + 1, *calls))
        self.assertEqual(self.day()['started'], 3)

    def test_the_newest_copy_of_a_chat_counts_once(self):
        noon = at(MONDAY)
        self.chat('tui', said(f'[TUI] {WORDS}', noon), name='same', bucket='old')
        self.chat('tui', said(f'[TUI] {WORDS}', noon), said(f'[TUI] {WORDS}', noon + 1), name='same', bucket='new')
        self.assertEqual(self.typed()['ocean'], 2)

    def test_the_databases_count_the_days_that_they_have_in_full(self):
        noon = at(TUESDAY)
        chat = self.chat('tui', said(f'[TUI] {WORDS}', at(MONDAY)), answer(at(MONDAY), ('bash', {})),
                         said(f'[TUI] {WORDS}', noon), answer(noon, ('bash', {})))
        job = self.chat('factory', said(f'[?] {WORDS}', noon), answer(noon, ('read', {})), cwd=JOB)
        used = {'fresh': 1, 'cached': 2, 'written': 3, 'output': 4}
        turn = {'session': chat, 'turn': 'one', 'round': 1, 'client': 'tui', 'at_ms': noon}
        self.usage({**turn, 'turn': 'zero', 'at_ms': at(MONDAY), **used},
                   {**turn, 'failure': 'overloaded'}, {**turn, **used}, {**turn, 'round': 2, **used},
                   {**turn, 'purpose': 'title', 'round': None, **used},
                   {**turn, 'session': 'gone', 'client': 'factory', 'turn': 'two', **used},
                   {**turn, 'session': None, 'client': None, 'turn': None, 'purpose': 'relay', **used})
        admitted = {'phase': 'running', 'labels': ['turn']}
        ended = [('error', 'turn_failed'), ('canceled', 'turn_cancelled'), ('canceled', 'turn_abandoned'),
                 ('finished', None)]
        self.events(
            (at(MONDAY, 1), 'daemon_started', 'boot', '', {'version': '0.1.0+0123456789ab'}),
            (at(MONDAY), 'tool_started', 'zero', chat, {'tool_name': 'bash'}),
            (noon, 'daemon_started', 'boot', '', {'version': WORDS}),
            *((noon, 'execution_admitted', f'turn-{number}', chat, admitted) for number in range(5)),
            *((noon, 'execution_finished', f'turn-{number}', chat, {'phase': phase, 'error_classification': why})
              for number, (phase, why) in enumerate(ended)),
            (noon, 'execution_phase_changed', 'turn-4', chat, {'from_phase': 'running', 'to_phase': 'canceled'}),
            (noon, 'tool_started', 'turn-0', chat, {'tool_name': 'grep'}),
            (noon, 'tool_started', 'turn-0', chat, {'tool_name': TOOL}),
            (noon, 'tool_started', 'turn-9', job, {'tool_name': 'read'}))
        before = sorted(self.ocean.iterdir())
        day = self.day(TUESDAY)
        self.assertEqual(sorted(self.ocean.iterdir()), before, 'reading left a file')
        owner, jobs = day['groups']['owner'], day['groups']['jobs']
        self.assertEqual((day['requests_from'], day['turns_from']), ('usage.db', 'observatory.db'))
        self.assertEqual([owner[name] for name in ('turns', 'failed', 'stopped', 'cut_off')], [5, 1, 1, 2])
        names = ('rounds', 'rounds_without_tokens', 'fresh', 'cached', 'written', 'output')
        self.assertEqual([owner[name] for name in names], [2, 1, 2, 4, 6, 8])
        self.assertEqual((owner['other_requests'], owner['other_tokens']), (1, 10))
        self.assertEqual((owner['tools'], jobs['tools']), ({'(another tool)': 1, 'grep': 1}, {'read': 1}))
        self.assertEqual((jobs['rounds'], day['groups']['others']['rounds']), (1, 0))
        self.assertEqual(day['versions'], ['0.1.0+0123456789ab', 'unknown'])
        # The databases begin on Monday, so they have only a part of it.
        day = self.day(MONDAY)
        self.assertEqual((day['requests_from'], day['turns_from']), ('chats', 'chats'))
        self.assertEqual(day['groups']['owner']['rounds'], 1)
        self.assertEqual(day['versions'], ['0.1.0+0123456789ab'])

    def test_the_database_of_the_version_with_truth_is_counted_and_a_later_one_stops_the_count(self):
        ran = (at(MONDAY, 1), 'daemon_started', 'boot', '', {'version': '0.1.0+0123456789ab'})
        self.events(ran, version=3)
        self.assertEqual(self.day(TUESDAY)['turns_from'], 'observatory.db')
        self.ocean.joinpath('observatory.db').unlink()
        self.events(ran, version=4)
        with self.assertRaises(SystemExit) as stopped:
            self.run_script()
        self.assertEqual(stopped.exception.code, 'stopped: observatory.db is from an Ocean that this script does not know')

    def test_a_turn_that_goes_on_after_midnight_counts_once(self):
        chat = self.chat('tui', said(f'[TUI] {WORDS}', at(MONDAY, 23)))
        admitted = {'phase': 'running', 'labels': ['turn']}
        self.events((at(MONDAY, -1), 'daemon_started', 'boot', '', {'version': '0.1.0'}),
                    (at(MONDAY, 23), 'execution_admitted', 'one', chat, admitted),
                    (at(TUESDAY, 1), 'execution_admitted', 'one', chat, admitted),
                    (at(TUESDAY, 2), 'execution_admitted', 'two', chat, admitted))
        # Each day in a run of its own, as the daily job does it.
        days = [self.day(day) for day in (MONDAY, TUESDAY)]
        self.assertEqual([day['turns_from'] for day in days], ['observatory.db'] * 2)
        self.assertEqual([day['groups']['owner']['turns'] for day in days], [1, 1])

    def test_a_day_keeps_the_version_that_started_long_before_it(self):
        ran = (at(MONDAY, 1), 'daemon_started', 'boot', '', {'version': '0.1.0+0123456789ab'})
        self.events(ran)
        self.day()
        self.ocean.joinpath('observatory.db').unlink()
        self.events((at(MONDAY, 2), 'tool_started', 'one', 'x', {'tool_name': 'bash'}))
        self.assertEqual(self.day(TUESDAY)['versions'], ['0.1.0+0123456789ab'])

    def test_a_file_that_cannot_be_read_is_told(self):
        self.ocean.joinpath('sessions/bucket/broken.json').write_text(WORDS)
        self.ocean.joinpath('sessions/bucket/list.json').write_text('[]')
        self.assertEqual(self.day()['unread'], 2)
        self.assertIn('Files that could not be read, once a day: 2.', self.run_script())

    def test_a_database_from_a_newer_ocean_stops_the_count(self):
        self.usage(version=2)
        with self.assertRaises(SystemExit) as stopped:
            self.run_script()
        self.assertEqual(stopped.exception.code, 'stopped: usage.db is from an Ocean that this script does not know')
        self.assertFalse(self.home.joinpath('.local').exists())


class OtherAppsTest(Fixture):
    def test_claude_code(self):
        def row(content=WORDS, uuid=None, **other):
            return {'type': 'user', 'uuid': uuid or str(next(self.names)), 'timestamp': iso(at(MONDAY)), 'cwd': FOLDER,
                    'message': {'role': 'user', 'content': content}, **other}

        def queued(mode, **other):
            attachment = {'type': 'queued_command', 'prompt': WORDS, 'commandMode': mode, **other}
            return {**row(), 'type': 'attachment', 'attachment': attachment}

        typed = [row(uuid='same', origin={'kind': 'human'}), row(), row([{'type': 'text', 'text': WORDS}]),
                 row('<command-name>/planted</command-name>'), queued('prompt'),
                 queued('prompt', origin={'kind': 'human'})]
        others = [
            row(origin={'kind': 'task-notification'}), row(isMeta=True), row(isSidechain=True),
            row(entrypoint='sdk-cli'), row([{'type': 'tool_result', 'content': WORDS}]),
            row('<task-notification>\n<task-id>'), row(isCompactSummary=True),
            row('[Request interrupted by user for tool use]'), row('<bash-stdout>x</bash-stdout>'), row(cwd=JOB),
            row(timestamp=iso(at(TUESDAY))), queued('task-notification'), {**row(), 'type': 'assistant'},
        ]
        self.lines('.claude/projects/planted-folder/a.jsonl', *typed, *others)
        self.lines('.claude/projects/planted-folder/new-shape.jsonl', row([WORDS]))
        # The chat goes on in a new file.
        self.lines('.claude/projects/planted-folder/b.jsonl', typed[0], row())
        day = self.day()
        self.assertEqual(day['typed'], {'ocean': 0, 'claude_code': len(typed) + 1, 'codex': 0, 'pi': 0})
        self.assertEqual(day['unread'], 1)

    def test_codex(self):
        def event(kind, day=MONDAY, **other):
            return {'timestamp': iso(at(day)), 'type': 'event_msg', 'payload': {'type': kind, **other}}

        def item(kind='UserMessage', name=None, **other):
            made = {'type': kind, 'id': name or str(next(self.names)), 'content': WORDS}
            return event('item_completed', item=made, **other)

        def chat(name, source, *rows, cwd=FOLDER, **other):
            about = {**event(None), 'type': 'session_meta', 'payload': {'source': source, 'cwd': cwd, **other}}
            self.lines(f'.codex/sessions/2026/12/21/rollout-{name}.jsonl', about, *rows)

        old = event('user_message', message=WORDS)
        chat('both-ways', 'cli', old, item(name='same'), old, item(), item('AgentMessage'), item(day=TUESDAY))
        chat('fork', 'vscode', item(name='same'), item())
        chat('old', 'cli', old, old)
        chat('helper', {'subagent': {'thread_spawn': {}}}, item())
        chat('helper-too', 'cli', item(), thread_source='subagent')
        chat('program', 'exec', item())
        chat('job', 'cli', item(), cwd=JOB)
        self.lines('.codex/archived_sessions/rollout-packed.jsonl.zst')
        day = self.day()
        self.assertEqual((day['typed']['codex'], day['unread']), (5, 1))

    def test_pi(self):
        def row(name, role='user', day=MONDAY, **other):
            message = {'role': role, 'content': WORDS, **other}
            return {'type': 'message', 'id': name, 'timestamp': iso(at(day)), 'message': message}

        def chat(path, *rows, cwd=FOLDER):
            self.lines(path, {'type': 'session', 'version': 3, 'timestamp': iso(at(MONDAY)), 'cwd': cwd}, *rows)

        chat('.pi/agent/sessions/--planted--/1.jsonl', row('a'), row('b'), row('c', 'assistant'), row('d', day=TUESDAY))
        chat('.pi/agent/sessions/--planted--/fork.jsonl', row('a'), row('e'))
        chat('.pi/agent/sessions/--job--/1.jsonl', row('f'), cwd=JOB)
        chat('.omp/agent/sessions/--planted--/1.jsonl', row('g', attribution='user'), row('h', attribution='agent'))
        # Helpers have a folder beside the chat. An older one does not say who wrote to it.
        chat('.omp/agent/sessions/--planted--/1/Helper.jsonl', row('i', attribution='agent'), row('j'))
        chat('.omp/agent/sessions/--planted--/1/Helper/Helper.jsonl', row('k'))
        self.assertEqual(self.typed()['pi'], 4)


class NewToolsTest(Fixture):
    def setUp(self):
        super().setUp()
        row = {'name': 'wait', 'since': TUESDAY.isoformat(), 'clients': ['tui', 'factory'], 'uses_per_week': 3}
        for name, value in (('NEW_TOOLS', [row]), ('TOOLS', {'bash', 'wait'})):
            patch = mock.patch.object(ocean_week, name, value)
            patch.start()
            self.addCleanup(patch.stop)

    def test_saved_chats_say_in_how_many_turns_it_was_offered_and_used(self):
        noon = at(TUESDAY)
        self.chat('tui', said(f'[TUI] {WORDS}', at(MONDAY)), answer(at(MONDAY), ('wait', {})),
                  said(f'[TUI] {WORDS}', noon), answer(noon, ('wait', {}), ('wait', {})), said(WORDS, noon + 1),
                  answer(noon + 1, ('call_tool', {'name': 'wait', 'arguments': {}})),
                  said(f'[TUI] {WORDS}', noon + 2), answer(noon + 2, ('bash', {})))
        self.chat('surface-web', said(f'[WEB] {WORDS}', noon), answer(noon, ('wait', {})))
        self.assertEqual(self.day(TUESDAY)['new_tools'], {'wait': {'offered': 2, 'used': 1}})
        self.assertIn('wait: offered in 2 turns, used in 1. 4 uses, and 3 a week are expected.\n',
                      self.run_script(today=WEDNESDAY))
        self.assertEqual(self.day(MONDAY)['new_tools'], {}, 'before its first day')

    def test_the_databases_say_it_too(self):
        noon = at(TUESDAY)
        chat = self.chat('tui', said(f'[TUI] {WORDS}', noon))
        web = self.chat('surface-web', said(f'[WEB] {WORDS}', noon))
        self.usage({'session': 'gone', 'turn': 'four', 'round': 1, 'client': 'factory', 'at_ms': noon})
        admitted, wait = {'phase': 'running', 'labels': ['turn']}, {'tool_name': 'wait'}
        self.events((at(MONDAY), 'daemon_started', 'boot', '', {'version': '0.1.0'}),
                    *((noon, 'execution_admitted', turn, session, admitted) for turn, session in (
                        ('one', chat), ('two', chat), ('three', web), ('four', 'gone'))),
                    *((noon, 'tool_started', turn, session, wait) for turn, session in (
                        ('one', chat), ('one', chat), ('three', web), ('four', 'gone'))))
        day = self.day(TUESDAY)
        self.assertEqual(day['turns_from'], 'observatory.db')
        self.assertEqual(day['new_tools'], {'wait': {'offered': 3, 'used': 2}})

    def test_a_tool_that_nobody_uses_has_to_change_and_then_to_go(self):
        def ending(weeks, uses=1):
            """What the report says after so many weeks with these uses in each."""
            days = [TUESDAY + datetime.timedelta(days=number) for number in range(7 * weeks)]
            self.ocean.joinpath('sessions/bucket/used.json').unlink(missing_ok=True)
            self.chat('tui', *(part for day in days for part in (
                said(f'[TUI] {WORDS}', at(day)), answer(at(day), *[('wait', {})] * (uses if day.weekday() == 1 else 0))
            )), name='used')
            folder = self.home / f'weeks-{weeks}-{uses}'
            tomorrow = days[-1] + datetime.timedelta(days=1)
            self.run_script('--weeks', str(folder), today=tomorrow, days=len(days))
            lines = self.run_script('--weeks', str(folder), today=tomorrow, days=7).splitlines()
            line, = [line for line in lines if line.startswith('wait:')]
            return line.removeprefix(f'wait: offered in 7 turns, used in 1. {uses} uses, and 3 a week are expected.')

        self.assertEqual(ending(1), '')
        self.assertEqual(ending(2), ' 2 weeks below: change its description or its place, once.')
        self.assertEqual(ending(3), ' 3 weeks below: change its description or its place, once.')
        self.assertEqual(ending(5), ' 4 weeks below: remove it.')
        self.assertEqual(ending(4, uses=3), '')

    def test_a_week_in_which_nobody_was_offered_it_says_nothing_against_it(self):
        self.assertIn('expected.\n', self.run_script(today=TUESDAY + datetime.timedelta(days=14), days=14))


class FilesTest(Fixture):
    def fill(self):
        noon = at(MONDAY)
        chat = self.chat('tui', said(f'[TUI] {WORDS}', noon), answer(noon, (TOOL, {'path': FOLDER}), ('swarm', {})))
        self.chat('planted-client', said(f'[?] {WORDS}', noon), answer(noon))
        self.events((at(MONDAY, -1), 'daemon_started', 'boot', '', {'version': f'0.1.0 {WORDS}'}),
                    (noon, 'tool_started', 'one', chat, {'tool_name': TOOL}))
        self.lines('.claude/projects/planted-folder/a.jsonl', {
            'type': 'user', 'uuid': 'a', 'timestamp': iso(noon), 'cwd': FOLDER,
            'message': {'role': 'user', 'content': WORDS}})

    def test_no_word_and_no_name_leaves_the_computer(self):
        self.fill()
        self.ocean.joinpath('sessions/bucket/planted-broken.json').write_text(WORDS)
        output = self.run_script(days=3)
        files = sorted(self.home.joinpath('.local/state/ocean/weeks').iterdir())
        self.assertEqual([file.name for file in files], ['2026-51.json', '2026-52.json'])
        for text in [output, *(file.read_text() for file in files)]:
            self.assertNotIn('planted', text)
        self.assertIn('typed by the owner', output)

    def test_an_error_names_nothing(self):
        self.fill()
        self.ocean.joinpath('usage.db').write_text('planted ' * 1000)
        done = subprocess.run(
            [sys.executable, '-B', ocean_week.__file__, '--home', self.home, '--from', '2026-12-21', '--days', '1'],
            capture_output=True, text=True, timeout=60)
        self.assertEqual((done.returncode, done.stdout, done.stderr), (1, '', 'stopped: DatabaseError\n'))

    def test_the_first_line_has_the_share_of_ocean(self):
        self.fill()
        lines = self.run_script().splitlines()
        self.assertEqual(lines[0].split()[4:6], ['Ocean', 'share'])
        self.assertEqual(lines[1].split(), ['2026-12-21', '1', '50%', '1', '0', '0', '0', '1', 'unknown'])
        self.assertIn('Chats in the cloud are not on this computer', '\n'.join(lines))

    def test_a_saved_day_stays_when_its_rows_are_gone(self):
        self.fill()
        first = self.day()
        file = self.home / '.local/state/ocean/weeks/2026-52.json'
        self.assertEqual(file.stat().st_mode & 0o777, 0o600)
        self.assertEqual(file.parent.stat().st_mode & 0o777, 0o700)
        before = (file.read_bytes(), file.stat().st_mtime_ns)
        for path in self.ocean.glob('sessions/bucket/*'):
            path.unlink()
        self.ocean.joinpath('observatory.db').unlink()
        self.run_script()
        self.assertEqual((file.read_bytes(), file.stat().st_mtime_ns), before)
        # The next day goes into the same file and leaves this one alone.
        self.assertEqual(self.day(TUESDAY, days=2)['typed']['ocean'], 0)
        self.assertEqual(self.day(), first)
        self.assertEqual([path.name for path in file.parent.iterdir()], ['2026-52.json'])

    def test_a_day_that_is_not_over_is_not_saved(self):
        self.fill()
        self.assertEqual(self.run_script('--from', MONDAY.isoformat(), today=MONDAY), 'no finished day\n')
        self.assertFalse(self.home.joinpath('.local').exists())

    def test_the_wrong_folder_saves_no_empty_days(self):
        with self.assertRaises(SystemExit) as stopped:
            self.run_script('--ocean', str(self.home))
        self.assertEqual(stopped.exception.code, 'stopped: there are no chats of Ocean in its config folder')
        self.assertFalse(self.home.joinpath('.local').exists())


class SameAsOceanTest(unittest.TestCase):
    def test_the_clients_are_those_of_ocean(self):
        table = (CRATES / 'ocean-core/src/clients.rs').read_text()
        rows = re.findall(r'^    Client \{ name: "([^"]+)",(?: flag: "([^"]+)",)?.*\.\.(\w+) \},$', table, re.M)
        self.assertEqual({name: flag or '?' for name, flag, group in rows if group == 'PERSON'}, ocean_week.PEOPLE)
        programs = {name for name, _, group in rows if group == 'PROGRAM'}
        self.assertLessEqual(ocean_week.SHARED, programs)
        chats = {name for name, _, group in rows if group == 'PERSON'} | set(
            re.findall(r'name: "([^"]+)",.* kind: Some\(Chat\),', table))
        self.assertIn('cli', chats)
        self.assertEqual({ocean_week.group_of_client(name, 0) for name in chats}, {'owner'})

    def test_the_words_that_ocean_writes_are_known(self):
        code = '\n'.join((CRATES / file).read_text() for file in (
            'ocean-core/src/lib.rs', 'ocean-core/src/wake.rs', 'ocean-protocol/src/types.rs',
            'ocean-runtime/src/context_checkpoint.rs', 'ocean-daemon/src/main.rs'))
        for words in (ocean_week.NOTE, ocean_week.WAKE, ocean_week.CONTINUED, ocean_week.IN_FULL, ocean_week.COMPACTED,
                      ocean_week.SPOKEN, ocean_week.HANDED_OVER):
            self.assertIn(f'"{words}', code)


@unittest.skipUnless(os.environ.get('OCEAN_EVAL_TEST_DAEMON'), 'requires a local daemon build')
class RealDaemonTest(Fixture):
    def test_real_daemon_leaves_the_same_numbers_in_its_chats_and_databases(self):
        call = {'name': 'bash', 'arguments': {'command': 'echo $((40 + 2))'}}
        case = {'id': 'one', 'model': 'glm/glm-5.4', 'env': {'OCEAN_YOLO': '1'}, 'profile': 'tui', 'prompt': WORDS,
                'steps': [{'reply': {'calls': [call]}}, {'reply': 'Done.'}, {'event': {'type': 'turn_finished'}},
                          # The daemon saves its requests a moment later.
                          {'http': 'GET /v1/usage', 'expect': {'usage.total.requests': 2}}], 'test': ['true']}
        suite = json.loads((HERE / 'eval-fixtures/smoke.json').read_text())
        self.home.joinpath('suite.json').write_text(json.dumps({**suite, 'cases': [case]}))
        repo = self.home / 'repo'
        subprocess.run(['git', 'init', '--quiet', '--object-format=sha1', repo], check=True, timeout=60)
        with (HERE / 'eval-fixtures/smoke.fast-import').open('rb') as seed:
            subprocess.run(['git', '-C', repo, 'fast-import', '--quiet'], stdin=seed, check=True, timeout=60)
        done = subprocess.run(
            [sys.executable, '-IB', HERE / 'ocean_eval.py', 'run', self.home / 'run', '--repo', repo,
             '--suite', self.home / 'suite.json', '--daemon', os.environ['OCEAN_EVAL_TEST_DAEMON']],
            capture_output=True, text=True, timeout=120)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.ocean = self.home / 'run/one/home/ocean'
        # Two days, in case that midnight was in between.
        first = datetime.date.today() - datetime.timedelta(days=1)

        def owner():
            days = ocean_week.Ocean(self.ocean, ocean_week.Span(first, 2)).days
            self.assertEqual(sum(day.typed['ocean'] for day in days.values()), 1)
            groups = [day.record()['groups']['owner'] for day in days.values()]
            return {day.versions[-1] for day in days.values() if day.versions}, {
                name: sum(group[name] for group in groups)
                for name in ('chats', 'turns', 'rounds', 'fresh', 'cached', 'written', 'output')
            }, [group['tools'] for group in groups if group['tools']]

        versions, from_chats, tools = owner()
        self.assertEqual((from_chats['turns'], from_chats['rounds'], tools), (1, 2, [{'bash': 1}]))
        self.assertGreater(from_chats['output'], 0)
        # Rows from the time before let the databases count for these days.
        old = at(first, -1)
        for name, table, row in (
                ('usage.db', 'requests', {'at_ms': old, 'purpose': 'turn', 'provider': 'x', 'api': 'x', 'model': 'x',
                                          'total_ms': 1, 'tries': 1}),
                ('observatory.db', 'observatory_events', {'cursor': 0, 'event_id': 'old', 'created_at': iso(old),
                                                          'kind': 'old', 'envelope_json': '{}'})):
            with contextlib.closing(sqlite3.connect(self.ocean / name)) as database, database:
                database.execute(f'INSERT INTO {table} ({", ".join(row)}) VALUES ({", ".join("?" * len(row))})',
                                 list(row.values()))
        self.assertEqual(owner(), (versions, from_chats, tools))
        self.assertRegex(versions.pop(), r'^\d+\.\d+\.\d+\+[0-9a-f]{12}$')


if __name__ == '__main__':
    unittest.main()
