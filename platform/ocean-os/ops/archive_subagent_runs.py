#!/usr/bin/env python3
"""Keep the results of the removed plugin ocean-subagents in a file without its secrets.

    python3 ops/archive_subagent_runs.py [folder with runs.json]

Run it once after the plugin is gone. It writes runs-archive.json beside runs.json, which
stays as it is. The archive has every run, but no decision_token, and a run that never ended
is `abandoned` there. Prints counts only.
"""
import argparse
import copy
import json
import os
import pathlib
import sys

ENDED = {'completed', 'failed', 'cancelled', 'lost'}
SECRET = 'decision_token'


class Refused(Exception):
    pass


def folder_of_the_plugin():
    if os.environ.get('OCEAN_SUBAGENT_STATE_DIR'):
        return pathlib.Path(os.environ['OCEAN_SUBAGENT_STATE_DIR']).expanduser()
    state = os.environ.get('XDG_STATE_HOME') or '~/.local/state'
    return pathlib.Path(state).expanduser() / 'ocean/subagents'


def take_secrets(value, taken):
    """Remove every decision_token from `value`, at any depth, and collect them."""
    if isinstance(value, dict):
        if SECRET in value:
            taken.append(value.pop(SECRET))
        for inner in value.values():
            take_secrets(inner, taken)
    elif isinstance(value, list):
        for inner in value:
            take_secrets(inner, taken)


def archived(saved):
    """The archive of `saved` and its counts."""
    runs = saved.get('runs') if isinstance(saved, dict) else None
    if not isinstance(runs, dict) or not all(isinstance(run, dict) for run in runs.values()):
        raise Refused('runs.json is not a file of the plugin ocean-subagents')
    archive, taken = copy.deepcopy(saved), []
    take_secrets(archive, taken)
    unfinished = [run for run in archive['runs'].values() if run.get('status') not in ENDED]
    for run in unfinished:
        run['status'] = 'abandoned'
    return archive, taken, {'runs': len(runs), 'abandoned': len(unfinished), 'secrets removed': len(taken)}


def check(path, saved, taken):
    """That the file `path` has every run of `saved` and none of the secrets `taken`."""
    text = path.read_text(encoding='utf-8')
    archive, left = json.loads(text), []
    runs = archive['runs']
    if len(runs) != len(saved['runs']) or runs.keys() != saved['runs'].keys():
        raise Refused('the archive does not have as many runs as runs.json')
    take_secrets(archive, left)
    if left or any(secret in text for secret in taken if isinstance(secret, str) and secret):
        raise Refused('a decision_token would be left in the archive')


def write(folder):
    saved = json.loads((folder / 'runs.json').read_text(encoding='utf-8'))
    archive, taken, counts = archived(saved)
    path = folder / 'runs-archive.json'
    # Never over an earlier archive, and from the first byte for its owner only.
    file = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with open(file, 'w', encoding='utf-8') as output:
            json.dump(archive, output, indent=2, sort_keys=True, ensure_ascii=False)
            output.flush()
            os.fsync(output.fileno())
        check(path, saved, taken)
    except BaseException:
        path.unlink()
        raise
    return counts


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('folder', nargs='?', type=pathlib.Path)
    try:
        counts = write(parser.parse_args().folder or folder_of_the_plugin())
    except Refused as error:
        return f'nothing written: {error}'
    except FileExistsError:
        return 'nothing written: there is a runs-archive.json already'
    except FileNotFoundError:
        return 'nothing written: there is no runs.json'
    except (OSError, ValueError):
        return 'nothing written: runs.json cannot be read, or the archive cannot be written'
    for name, count in counts.items():
        print(f'{name}: {count}')
    return 0


if __name__ == '__main__':
    sys.exit(main())
