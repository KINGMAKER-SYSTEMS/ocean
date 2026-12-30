"""Select what a change can affect. When this fails, the workflow builds everything."""
import functools
import os
import pathlib
import posixpath
import re
import subprocess

COMPONENTS = {'ocean': 'platform/ocean-os', 'surface': 'apps/ocean-surface'}
INSTALLERS = tuple(f'platform/ocean-os/{folder}/' for folder in ('ops', 'deploy', 'packaging'))
LINK = re.compile(r'"(\.\./[^"]+)"')
# A Mac is scarce, so it tests only what may differ there: these paths, and Rust code near a line for one system.
MAC = tuple(f'platform/ocean-os/{path}' for path in (
    'Cargo.', 'rust-toolchain', 'crates/ocean-hands/', 'crates/ocean-spawn/', 'crates/ocean-walker/',
    'integrations/ocean-buddy/', 'integrations/ocean-imessage/'))
MAC_CODE = re.compile(rb'target_os = "(macos|linux)"|target_vendor = "apple"')


def under(path, folder):
    return path == folder or path.startswith(folder + '/')


def grep(*args):
    """The lines `git grep` finds in the checkout, as (file, line)."""
    found = subprocess.run(['git', 'grep', '-F', *args], stdout=subprocess.PIPE)
    if found.returncode > 1:
        raise RuntimeError('git grep failed')
    return [line.partition(':')[::2] for line in found.stdout.decode(errors='replace').splitlines()]


@functools.cache
def manifest_folder(folder):
    """The nearest folder at or above `folder` that holds a Cargo.toml, found once per folder."""
    if not folder or os.path.exists(f'{folder}/Cargo.toml'):
        return folder
    return manifest_folder(posixpath.dirname(folder))


def package(file):
    """The folder of the nearest Cargo.toml, where `CARGO_MANIFEST_DIR` points."""
    return manifest_folder(posixpath.dirname(file))


def links(component):
    """What a component compiles from outside its folder, and what that links in turn.

    A link is a quoted `../` path in a manifest or in Rust code: a path dependency, `#[path]` or `include_str!`. The
    component's own tests also read paths joined to `CARGO_MANIFEST_DIR`; those of a package it links do not run with
    it. A package with a `workspace = true` key also links its workspace's manifest.
    """
    found, unread = set(), [component]
    while unread:
        for file, code in grep('-e', '"../', '-e', 'workspace = true', '--', unread.pop()):
            if not file.endswith(('/Cargo.toml', '.rs')):
                continue
            folders = {posixpath.dirname(file)}
            if under(file, component):
                folders.add(package(file))
            targets = {posixpath.normpath(posixpath.join(folder, target))
                       for target in LINK.findall(code) for folder in folders}
            if 'workspace = true' in code:
                targets |= {f'{folder}/Cargo.toml' for folder in COMPONENTS.values() if under(file, folder)}
            for path in targets - found:
                if not under(path, component) and not path.startswith('..'):
                    found.add(path)
                    unread.append(path)
    return found


def docs_names(path):
    """The names Rust code could use for a document under a `docs` folder: itself and its folders; None otherwise."""
    if not path.endswith('.md') or path.endswith('/AGENTS.md'):
        return None
    _, docs, name = f'/{path}'.partition('/docs/')
    if not docs:
        return None
    return [name, *map(str, pathlib.PurePosixPath(name).parents)][:-1]


def read_by_code(paths):
    """The lines of Rust code, from one `git grep`, that name a document under `docs` or a folder of it."""
    names = {name for path in paths for name in docs_names(path) or ()}
    if not names:
        return []
    return [code for _, code in grep(*(arg for name in sorted(names) for arg in ('-e', f'docs/{name}"')), '--', '*.rs')]


def only_read_by_people(path, lines=None):
    """Whether a file is documentation that no Rust code names, by itself or by a folder below `docs`.

    `lines` is what `read_by_code` found for a batch of paths; without it, this file is searched alone.
    """
    if path.endswith('/AGENTS.md') or path in ('AGENTS.md', 'events.md'):
        return True
    if not path.endswith('.md'):
        return False
    names = docs_names(path)
    if names is None:
        return '/' not in path
    if lines is None:
        lines = read_by_code([path])
    return not any(f'docs/{name}"' in code for name in names for code in lines)


def near_mac_code(base):
    """Whether the change is within 30 lines of Rust code that a Mac compiles differently."""
    diff = subprocess.run(['git', 'diff', '-U30', '--no-renames', base, 'HEAD', '--', '*.rs'],
                          check=True, stdout=subprocess.PIPE)
    return MAC_CODE.search(diff.stdout) is not None


def build_scope(paths):
    scope = dict.fromkeys([*COMPONENTS, 'installers', 'mac'], False)
    inputs = {name: {folder, *links(folder)} for name, folder in COMPONENTS.items()}
    lines = read_by_code(paths)
    for path in paths:
        if not path or only_read_by_people(path, lines):
            continue
        if path.startswith(('.github/', '.cargo/')) or '/' not in path:
            return dict.fromkeys(scope, True)
        for name, folders in inputs.items():
            scope[name] |= any(under(path, folder) for folder in folders)
        scope['installers'] |= path.startswith(INSTALLERS)
        scope['mac'] |= path.startswith(MAC)
    return scope


def main():
    base = os.environ['BASE_SHA']
    diff = subprocess.run(['git', 'diff', '--name-only', '--no-renames', '-z', base, 'HEAD'],
                          check=True, stdout=subprocess.PIPE)
    scope = build_scope(diff.stdout.decode().split('\0'))
    scope['mac'] |= scope['ocean'] and near_mac_code(base)
    with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
        for name, needed in scope.items():
            print(f'{name}={str(needed).lower()}', file=output)


if __name__ == '__main__':
    main()
