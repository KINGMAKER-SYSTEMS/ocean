"""Select what a change can affect. When this fails, the workflow builds everything."""
import os
import posixpath
import re
import subprocess

COMPONENTS = {'ocean': 'platform/ocean-os', 'surface': 'apps/ocean-surface'}
INSTALLERS = tuple(f'platform/ocean-os/{folder}/' for folder in ('ops', 'deploy', 'packaging'))
LINK = re.compile(r'"(\.\./[^"]+)"')


def under(path, folder):
    return path == folder or path.startswith(folder + '/')


def links(component):
    """What a component compiles from outside its folder, and what that links in turn.

    A link is a quoted `../` path in a manifest or in Rust code: a path dependency, `#[path]` or `include_str!`.
    """
    found, unread = set(), [component]
    while unread:
        lines = subprocess.run(['git', 'grep', '-F', '"../', '--', unread.pop()], stdout=subprocess.PIPE)
        if lines.returncode > 1:
            raise RuntimeError('git grep failed')
        for line in lines.stdout.decode(errors='replace').splitlines():
            file, _, code = line.partition(':')
            if not file.endswith(('/Cargo.toml', '.rs')):
                continue
            for target in LINK.findall(code):
                path = posixpath.normpath(posixpath.join(posixpath.dirname(file), target))
                if not under(path, component) and path not in found:
                    found.add(path)
                    unread.append(path)
    return found


def build_scope(paths):
    scope = dict.fromkeys([*COMPONENTS, 'installers'], False)
    inputs = {name: {folder, *links(folder)} for name, folder in COMPONENTS.items()}
    for path in paths:
        # Only repository documentation is exempt. Embedded Markdown under
        # source/profile directories still counts as a build input.
        if not path or path.endswith('/AGENTS.md') or path in ('AGENTS.md', 'events.md'):
            continue
        if path.endswith('.md') and ('/docs/' in path or path.startswith('docs/') or '/' not in path):
            continue
        if path.startswith(('.github/', '.cargo/')) or '/' not in path:
            return dict.fromkeys(scope, True)
        for name, folders in inputs.items():
            scope[name] |= any(under(path, folder) for folder in folders)
        scope['installers'] |= path.startswith(INSTALLERS)
    return scope


def main():
    diff = subprocess.run(['git', 'diff', '--name-only', '--no-renames', '-z', os.environ['BASE_SHA'], 'HEAD'],
                          check=True, stdout=subprocess.PIPE)
    scope = build_scope(diff.stdout.decode().split('\0'))
    with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
        for name, needed in scope.items():
            print(f'{name}={str(needed).lower()}', file=output)


if __name__ == '__main__':
    main()
