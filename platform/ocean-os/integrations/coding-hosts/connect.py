#!/usr/bin/env python3
"""Connect coding hosts to Ocean's existing MCP bridge; preview unless --apply."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import secrets
import stat
import subprocess
import sys
import tomllib

LIMIT = 2 * 1024 * 1024
HOSTS = {
    'grok': (('.grok', 'config.toml'), 'toml'),
    'cursor': (('.cursor', 'mcp.json'), 'json'),
    'claude': (('.claude.json',), 'json'),
    'codex': (('.codex', 'config.toml'), 'toml'),
}


class Refused(Exception):
    pass


def no_duplicates(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise Refused('duplicate JSON key')
        result[key] = value
    return result


@contextmanager
def parent_fd(home, parts, create=False):
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    fd = os.open(home, flags)
    try:
        for part in parts[:-1]:
            info = os.fstat(fd)
            if info.st_uid != os.getuid() or info.st_mode & 0o022:
                raise Refused('configuration directory has unsafe ownership or permissions')
            try:
                child = os.open(part, flags, dir_fd=fd)
            except FileNotFoundError:
                if not create:
                    yield None
                    return
                os.mkdir(part, 0o700, dir_fd=fd)
                child = os.open(part, flags, dir_fd=fd)
            os.close(fd)
            fd = child
        info = os.fstat(fd)
        if info.st_uid != os.getuid() or info.st_mode & 0o022:
            raise Refused('configuration directory has unsafe ownership or permissions')
        yield fd
    finally:
        os.close(fd)


def read_at(fd, name):
    if fd is None:
        return None
    try:
        source = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
    except FileNotFoundError:
        return None
    try:
        info = os.fstat(source)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_nlink != 1 or info.st_mode & 0o022:
            raise Refused('configuration must be an owned, single-link regular file')
        if info.st_size > LIMIT:
            raise Refused('configuration too large')
        chunks = bytearray()
        while len(chunks) <= LIMIT:
            chunk = os.read(source, min(65536, LIMIT + 1 - len(chunks)))
            if not chunk:
                break
            chunks.extend(chunk)
        if len(chunks) > LIMIT:
            raise Refused('configuration too large')
        return bytes(chunks)
    finally:
        os.close(source)


def projection(host, before, executable, daemon):
    kind = HOSTS[host][1]
    text = before.decode('utf-8') if before is not None else ''
    data = (json.loads(text, object_pairs_hook=no_duplicates) if text.strip() else {}) if kind == 'json' else tomllib.loads(text)
    if not isinstance(data, dict):
        raise Refused('configuration root must be an object')
    key = 'mcpServers' if kind == 'json' else 'mcp_servers'
    servers = data.get(key, {})
    if not isinstance(servers, dict):
        raise Refused('MCP server registry must be an object')
    desired = {'command': str(executable), 'args': ['--daemon', daemon, 'serve']}
    existing = servers.get('ocean')
    if 'ocean' in servers:
        # Never replace a host's authority, headers, environment or approval policy.
        if isinstance(existing, dict) and existing.get('command') == desired['command'] and existing.get('args') == desired['args']:
            if set(existing) <= {'command', 'args', 'type'} and existing.get('type', 'stdio') == 'stdio':
                return before
        raise Refused('an ocean server already exists with different settings; review it explicitly')
    if kind == 'json':
        servers['ocean'] = desired
        data[key] = servers
        return (json.dumps(data, indent=2, ensure_ascii=False) + '\n').encode()
    # Append only a new table; preserve all existing TOML bytes and comments.
    addition = '\n[mcp_servers.ocean]\ncommand = ' + json.dumps(str(executable), ensure_ascii=False) + '\nargs = ' + json.dumps(desired['args'], ensure_ascii=False) + '\n'
    result = (text + addition).encode()
    parsed = tomllib.loads(result.decode())
    if parsed.get('mcp_servers', {}).get('ocean') != desired:
        raise Refused('host TOML cannot represent the new server without rewriting existing settings')
    return result


def write_new(fd, name, body):
    out = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=fd)
    with os.fdopen(out, 'wb') as stream:
        stream.write(body)
        stream.flush()
        os.fsync(stream.fileno())


def apply_one(home, host, before, after):
    if before == after:
        return
    parts = HOSTS[host][0]
    with parent_fd(home, parts, create=True) as fd:
        name = parts[-1]
        if read_at(fd, name) != before:
            raise Refused('configuration changed since preview; no overwrite attempted')
        suffix = secrets.token_hex(8)
        if before is not None:
            write_new(fd, name + '.ocean-backup-' + suffix, before)
        temporary = name + '.ocean-stage-' + suffix
        write_new(fd, temporary, after)
        try:
            if read_at(fd, name) != before:
                raise Refused('configuration changed during staging; no overwrite attempted')
            os.replace(temporary, name, src_dir_fd=fd, dst_dir_fd=fd)
            os.fsync(fd)
        finally:
            try:
                os.unlink(temporary, dir_fd=fd)
            except FileNotFoundError:
                pass


def check_bridge(executable, daemon):
    path = Path(executable)
    if not path.is_absolute() or path.is_symlink():
        raise Refused('use an absolute, non-symlink MCP executable')
    info = path.stat()
    if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o022 or not os.access(path, os.X_OK):
        raise Refused('MCP executable must be owned, executable and not group/world writable')
    requests = [
        {'jsonrpc': '2.0', 'id': 1, 'method': 'initialize', 'params': {'protocolVersion': '2024-11-05', 'capabilities': {}, 'clientInfo': {'name': 'ocean-host-connect', 'version': '1'}}},
        {'jsonrpc': '2.0', 'method': 'notifications/initialized'},
        {'jsonrpc': '2.0', 'id': 2, 'method': 'tools/list', 'params': {}},
    ]
    result = subprocess.run([str(path), '--daemon', daemon, 'serve'], input=''.join(json.dumps(r) + '\n' for r in requests), capture_output=True, text=True, timeout=10)
    if result.returncode or len(result.stdout) > LIMIT:
        raise Refused('MCP discovery failed; diagnostics withheld')
    responses = [json.loads(line) for line in result.stdout.splitlines() if line.strip()]
    if not all(isinstance(r, dict) for r in responses):
        raise Refused('invalid MCP discovery reply')
    initialization = next((r.get('result') for r in responses if r.get('id') == 1), None)
    if not isinstance(initialization, dict) or not isinstance(initialization.get('protocolVersion'), str):
        raise Refused('MCP initialization failed')
    answer = next((r for r in responses if r.get('id') == 2), {})
    result_body = answer.get('result')
    if not isinstance(result_body, dict) or not isinstance(result_body.get('tools'), list):
        raise Refused('invalid MCP tool discovery reply')
    tools = result_body['tools']
    if not all(isinstance(t, dict) and isinstance(t.get('name'), str) for t in tools):
        raise Refused('invalid MCP tool metadata')
    names = {t['name'] for t in tools}
    if 'ocean_prompt' in names or not {'ocean_health', 'ocean_rooms', 'ocean_room_read', 'ocean_sessions'} <= names:
        raise Refused('use the current bounded Ocean bridge; legacy direct-prompt bridges are not accepted')


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--host', action='append', choices=HOSTS, help='repeat; default is all four hosts')
    parser.add_argument('--mcp', required=True, type=Path)
    parser.add_argument('--daemon', default='http://127.0.0.1:4780')
    parser.add_argument('--apply', action='store_true')
    args = parser.parse_args(argv)
    # Match the bridge's numeric-loopback-only contract before executing it.
    from urllib.parse import urlsplit
    url = urlsplit(args.daemon)
    if url.scheme != 'http' or url.hostname not in ('127.0.0.1', '::1') or url.username is not None or url.password is not None or url.path not in ('', '/') or url.query or url.fragment:
        raise Refused('daemon must be a numeric loopback HTTP origin')
    if url.port is not None and not 1 <= url.port <= 65535:
        raise Refused('invalid daemon port')
    check_bridge(args.mcp, args.daemon)
    home = Path.home()
    plans = []
    for host in dict.fromkeys(args.host or HOSTS):
        with parent_fd(home, HOSTS[host][0]) as fd:
            before = read_at(fd, HOSTS[host][0][-1])
        after = projection(host, before, args.mcp, args.daemon)
        plans.append((host, before, after))
    # Preflight every host before any write. There is no cross-file transaction;
    # each completed write is atomic and reports separately if a later one fails.
    for host, before, after in plans:
        if args.apply:
            apply_one(home, host, before, after)
        print(json.dumps({'host': host, 'status': 'unchanged' if before == after else 'connected' if args.apply else 'would_connect'}))
    return 0


if __name__ == '__main__':
    try:
        sys.exit(main())
    except Refused as error:
        print(f'Refused: {error}. Earlier reported writes may have completed.', file=sys.stderr)
        sys.exit(1)
    except (OSError, ValueError, subprocess.SubprocessError):
        print('Connection refused or failed; no credentials or raw configuration emitted. Earlier reported writes may have completed.', file=sys.stderr)
        sys.exit(1)
