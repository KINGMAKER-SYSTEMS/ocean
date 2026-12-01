import importlib.util
import json
import os
from pathlib import Path
import stat
import tempfile
import tomllib
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('connect', Path(__file__).with_name('connect.py'))
c = importlib.util.module_from_spec(spec)
spec.loader.exec_module(c)

MCP = Path('/opt/ocean/ocean-mcp')
DAEMON = 'http://127.0.0.1:4780'


class ConnectTests(unittest.TestCase):
    def test_all_host_formats(self):
        for host, (_, kind) in c.HOSTS.items():
            with self.subTest(host=host):
                result = c.projection(host, None, MCP, DAEMON)
                data = json.loads(result) if kind == 'json' else tomllib.loads(result.decode())
                key = 'mcpServers' if kind == 'json' else 'mcp_servers'
                self.assertEqual(data[key]['ocean']['command'], str(MCP))
                self.assertEqual(data[key]['ocean']['args'], ['--daemon', DAEMON, 'serve'])
                self.assertEqual(c.projection(host, result, MCP, DAEMON), result)

    def test_non_bmp_executable_path_round_trips_in_toml(self):
        binary = Path('/opt/engine-\U0001f30a/ocean-mcp')
        for host in ('grok', 'codex'):
            data = tomllib.loads(c.projection(host, None, binary, DAEMON).decode())
            self.assertEqual(data['mcp_servers']['ocean']['command'], str(binary))

    def test_unrelated_json_settings_survive(self):
        original = {'theme': 'dark', 'mcpServers': {'unrelated': {'env': {'KEY': 'synthetic-secret'}}}}
        result = json.loads(c.projection('cursor', json.dumps(original).encode(), MCP, DAEMON))
        self.assertEqual(result['theme'], 'dark')
        self.assertEqual(result['mcpServers']['unrelated'], original['mcpServers']['unrelated'])

    def test_toml_prefix_and_comments_preserved(self):
        before = b'# existing comment\nmodel = "unchanged"\n[mcp_servers.other]\ncommand = "other"\n'
        for host in ('grok', 'codex'):
            self.assertTrue(c.projection(host, before, MCP, DAEMON).startswith(before))

    def test_conflict_never_overwritten(self):
        for existing in [{'command': 'other'}, None, False]:
            before = json.dumps({'mcpServers': {'ocean': existing}}).encode()
            with self.subTest(existing=existing):
                with self.assertRaises(c.Refused):
                    c.projection('cursor', before, MCP, DAEMON)

    def test_existing_approval_and_environment_are_not_silently_changed(self):
        for key, value in [('env', {'TOKEN': 'synthetic'}), ('disabled', True), ('alwaysAllow', ['*'])]:
            data = {'command': str(MCP), 'args': ['--daemon', DAEMON, 'serve'], key: value}
            with self.assertRaises(c.Refused):
                c.projection('cursor', json.dumps({'mcpServers': {'ocean': data}}).encode(), MCP, DAEMON)

    def test_duplicate_json_refused(self):
        with self.assertRaises(c.Refused):
            c.projection('claude', b'{"mcpServers":{},"mcpServers":{}}', MCP, DAEMON)

    def test_invalid_shape_refused(self):
        for before in [b'[]', b'{"mcpServers":[]}', b'null']:
            with self.assertRaises(c.Refused):
                c.projection('cursor', before, MCP, DAEMON)

    def test_preview_does_not_create_directories(self):
        with tempfile.TemporaryDirectory() as root:
            with c.parent_fd(root, c.HOSTS['cursor'][0]) as fd:
                self.assertIsNone(c.read_at(fd, 'mcp.json'))
            self.assertEqual(list(Path(root).iterdir()), [])

    def test_atomic_write_backup_permissions_and_idempotence(self):
        with tempfile.TemporaryDirectory() as root:
            home = Path(root)
            before = b'{"mcpServers":{"other":{"command":"other"}}}\n'
            (home / '.cursor').mkdir()
            file = home / '.cursor/mcp.json'
            file.write_bytes(before)
            after = c.projection('cursor', before, MCP, DAEMON)
            c.apply_one(home, 'cursor', before, after)
            self.assertEqual(file.read_bytes(), after)
            backups = list(file.parent.glob('*.ocean-backup-*'))
            self.assertEqual(len(backups), 1)
            self.assertEqual(backups[0].read_bytes(), before)
            self.assertEqual(stat.S_IMODE(backups[0].stat().st_mode), 0o600)
            self.assertEqual(stat.S_IMODE(file.stat().st_mode), 0o600)
            c.apply_one(home, 'cursor', after, after)
            self.assertEqual(len(list(file.parent.glob('*.ocean-backup-*'))), 1)

    def test_concurrent_change_refused(self):
        with tempfile.TemporaryDirectory() as root:
            home = Path(root)
            (home / '.cursor').mkdir()
            file = home / '.cursor/mcp.json'
            file.write_bytes(b'changed')
            with self.assertRaises(c.Refused):
                c.apply_one(home, 'cursor', None, b'{}')
            self.assertEqual(file.read_bytes(), b'changed')

    def test_symlink_parent_and_leaf_refused(self):
        with tempfile.TemporaryDirectory() as root, tempfile.TemporaryDirectory() as outside:
            home = Path(root)
            (home / '.cursor').symlink_to(outside, target_is_directory=True)
            with self.assertRaises(OSError):
                with c.parent_fd(home, c.HOSTS['cursor'][0]):
                    pass
            (home / '.cursor').unlink()
            (home / '.cursor').mkdir()
            (home / '.cursor/mcp.json').symlink_to(Path(outside) / 'target')
            with c.parent_fd(home, c.HOSTS['cursor'][0]) as fd:
                with self.assertRaises(OSError):
                    c.read_at(fd, 'mcp.json')

    def test_hardlinked_and_oversize_config_refused(self):
        with tempfile.TemporaryDirectory() as root:
            home = Path(root)
            p = home / '.claude.json'
            p.write_bytes(b'{}')
            os.link(p, home / 'second')
            with c.parent_fd(home, c.HOSTS['claude'][0]) as fd:
                with self.assertRaises(c.Refused): c.read_at(fd, p.name)
            (home / 'second').unlink()
            with p.open('wb') as f: f.truncate(c.LIMIT + 1)
            with c.parent_fd(home, c.HOSTS['claude'][0]) as fd:
                with self.assertRaises(c.Refused): c.read_at(fd, p.name)

    def test_nonloopback_daemon_refused_before_execution(self):
        with patch.object(c, 'check_bridge') as check:
            for origin in ['https://127.0.0.1', 'http://example.com', 'http://u:p@127.0.0.1', 'http://127.0.0.1/path', 'http://127.0.0.1/#x']:
                with self.assertRaises(c.Refused): c.main(['--mcp', str(MCP), '--daemon', origin])
            check.assert_not_called()

    def test_legacy_direct_prompt_bridge_refused(self):
        with tempfile.TemporaryDirectory() as root:
            binary = Path(root) / 'ocean-mcp'
            binary.write_text('#!/bin/sh\n')
            binary.chmod(0o700)
            legacy = {'id': 2, 'result': {'tools': [{'name': n} for n in ['ocean_prompt', 'ocean_rooms', 'ocean_health', 'ocean_room_read', 'ocean_sessions']]}}
            with patch.object(c.subprocess, 'run', return_value=c.subprocess.CompletedProcess([], 0, json.dumps({'id': 1, 'result': {'protocolVersion': '2024-11-05'}})+'\n'+json.dumps(legacy)+'\n', '')):
                with self.assertRaises(c.Refused): c.check_bridge(binary, DAEMON)


    def test_discovery_accepts_bounded_bridge_and_rejects_malformed_replies(self):
        with tempfile.TemporaryDirectory() as root:
            binary = Path(root) / 'ocean-mcp'
            binary.write_text('#!/bin/sh\n')
            binary.chmod(0o700)
            init = {'id': 1, 'result': {'protocolVersion': '2024-11-05'}}
            listing = {'id': 2, 'result': {'tools': [{'name': n} for n in ['ocean_rooms', 'ocean_health', 'ocean_room_read', 'ocean_sessions']]}}
            good = json.dumps(init)+'\n'+json.dumps(listing)+'\n'
            with patch.object(c.subprocess, 'run', return_value=c.subprocess.CompletedProcess([], 0, good, '')):
                c.check_bridge(binary, DAEMON)
            for bad in ['[]\n', json.dumps({'id': 2, 'result': None}), json.dumps(init)+'\n'+json.dumps({'id': 2, 'result': {'tools': [None]}}), json.dumps(listing)]:
                with patch.object(c.subprocess, 'run', return_value=c.subprocess.CompletedProcess([], 0, bad, '')):
                    with self.assertRaises(c.Refused): c.check_bridge(binary, DAEMON)

    def test_preflight_conflict_in_later_host_prevents_all_writes(self):
        with tempfile.TemporaryDirectory() as root:
            home = Path(root)
            (home / '.cursor').mkdir()
            file = home / '.cursor/mcp.json'
            before = b'{"mcpServers":{"ocean":{"command":"other"}}}'
            file.write_bytes(before)
            with patch.object(c.Path, 'home', return_value=home), patch.object(c, 'check_bridge'):
                with self.assertRaises(c.Refused):
                    c.main(['--host', 'grok', '--host', 'cursor', '--mcp', str(MCP), '--apply'])
            self.assertFalse((home / '.grok').exists())
            self.assertEqual(file.read_bytes(), before)

    def test_group_writable_config_refused(self):
        with tempfile.TemporaryDirectory() as root:
            home = Path(root)
            p = home / '.claude.json'
            p.write_bytes(b'{}')
            p.chmod(0o660)
            with c.parent_fd(home, c.HOSTS['claude'][0]) as fd:
                with self.assertRaises(c.Refused): c.read_at(fd, p.name)

    def test_changed_during_staging_is_not_overwritten(self):
        with tempfile.TemporaryDirectory() as root:
            home = Path(root)
            (home / '.cursor').mkdir()
            p = home / '.cursor/mcp.json'
            before = b'{}'
            p.write_bytes(before)
            actual_write = c.write_new
            def racing_write(fd, name, body):
                actual_write(fd, name, body)
                if '.ocean-stage-' in name:
                    p.write_bytes(b'concurrent update')
            with patch.object(c, 'write_new', side_effect=racing_write):
                with self.assertRaises(c.Refused): c.apply_one(home, 'cursor', before, b'new')
            self.assertEqual(p.read_bytes(), b'concurrent update')
            self.assertEqual(list(p.parent.glob('*.ocean-stage-*')), [])


if __name__ == '__main__':
    unittest.main()
