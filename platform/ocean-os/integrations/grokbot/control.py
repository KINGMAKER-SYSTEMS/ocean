"""Scoped, durable client of ordinary Ocean turns. No provider or worker runtime."""
from contextlib import contextmanager
import fcntl
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import secrets
import shlex
import subprocess
import sqlite3
import stat
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

MAX_REPLY = 1024 * 1024
MAX_WORKSPACES = 1000
MAX_DISCOVERY_DIRS = 50000
MAX_DISCOVERY_DEPTH = 8
BUNDLE_DIR_SUFFIXES = (
    '.app', '.bundle', '.framework', '.plugin', '.kext', '.lproj',
    '.xcodeproj', '.xcworkspace', '.photoslibrary', '.logicx', '.scptd',
)
WORKSPACE_NAME_MAX = 240
DEFAULT_MAX_ACTIVE = 16
DEFAULT_MAX_TASKS = 2000
DEFAULT_MAX_OPERATIONS = 20000
DEFAULT_ALLOW_SHARED = True
MAX_PAGE_COUNT = 65536
WORKSPACE_NAME_RE = re.compile(r'[a-z][a-z0-9_-]{0,62}(?:/[a-z0-9][a-z0-9._-]{0,62}){0,15}$')
ROOT_NAME_RE = re.compile(r'[a-z][a-z0-9_-]{0,47}$')
SKIP_DIR_NAMES = frozenset({
    'library', 'node_modules', '__pycache__', 'caches', 'deriveddata',
    'trash', '.trash', 'vendor', 'venv', '.venv', '.tox', 'env',
    'dist', 'build', 'target', 'coverage', '.next', '.turbo', '.cache',
    'application support', 'containers', 'group containers',
    'applications', 'music', 'movies', 'pictures', 'public',
    # Never walk these: previous home-root discovery blocked on Desktop/iCloud/USB.
    'desktop', 'documents', 'downloads', 'icloud',
    'mobile documents', 'cloudstorage',
})
FORBIDDEN_SCAN_MARKERS = ('desktop', 'documents', 'downloads', 'icloud', 'mobile documents', 'cloudstorage')
MAX_WORKTREES_PER_REPO = 20
DEFAULT_GITHUB_REFRESH = 900
GITHUB_CACHE_NAME = 'github-repos.json'
ACTIVE = {'dispatching', 'unresolved', 'queued', 'running', 'waiting_for_permission', 'cancelling'}
STATE_MAP = {'completed': 'completed', 'errored': 'failed', 'cancelled': 'cancelled',
             'queued': 'queued', 'running': 'running', 'waiting_for_permission': 'waiting_for_permission', 'cancelling': 'cancelling'}
MESSAGE_ID_NAMESPACE = uuid.UUID('9c4f2b17-6d3a-5e80-9b21-7f4a8d0c6e35')


class Refused(Exception):
    """Controlled diagnostic: never include an upstream body or secret."""


def text(value, maximum=12000):
    if not isinstance(value, str) or not value.strip() or len(value.encode()) > maximum:
        raise Refused('invalid or oversized text')
    return value.strip()


def identifier(value):
    try:
        return str(uuid.UUID(value))
    except (ValueError, TypeError, AttributeError):
        raise Refused('invalid identifier') from None


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(',', ':'), allow_nan=False)


def workspace_name(value):
    name = text(value, WORKSPACE_NAME_MAX)
    if not WORKSPACE_NAME_RE.fullmatch(name) or any(part in ('.', '..') for part in name.split('/')):
        raise Refused('invalid workspace grant')
    return name


def root_name(value):
    if not isinstance(value, str) or not ROOT_NAME_RE.fullmatch(value):
        raise Refused('invalid workspace root')
    return value


def _inside(path, root):
    try:
        path.relative_to(root)
        return True
    except ValueError:
        return False


def _resolved_dir(value):
    if not isinstance(value, str) or not Path(value).is_absolute():
        raise Refused('invalid workspace grant')
    path = Path(value).resolve(strict=True)
    if not path.is_dir():
        raise Refused('workspace grant must be a directory')
    return path


def sanitize_relpath(rel):
    parts = []
    for raw in Path(rel).parts:
        s = re.sub(r'[^a-z0-9._-]+', '-', raw.lower()).strip('-._')
        s = re.sub(r'-{2,}', '-', s)
        if not s or s in ('.', '..') or not re.fullmatch(r'[a-z0-9][a-z0-9._-]{0,62}', s):
            continue
        parts.append(s)
    if not parts:
        return None
    name = '/'.join(parts)
    if len(name) > WORKSPACE_NAME_MAX or not WORKSPACE_NAME_RE.fullmatch(name):
        return None
    return name



def _forbidden_scan_path(path):
    parts = [part.lower() for part in Path(path).parts]
    if any(part in FORBIDDEN_SCAN_MARKERS for part in parts):
        return True
    rendered = str(path)
    return 'Mobile Documents' in rendered or 'CloudStorage' in rendered


def parse_github_remote(url):
    """Return owner/repo for a GitHub remote, or None. Strips userinfo so tokens never leak."""
    if not isinstance(url, str) or not url.strip():
        return None
    raw = url.strip()
    raw = re.sub(r'^(https?://)[^/]*@', r'\1', raw, flags=re.I)
    raw = re.sub(r'^ssh://[^@/]+@', 'ssh://git@', raw, flags=re.I)
    patterns = (
        r'(?:https?://|git://)(?:www\.)?github\.com/([^/]+)/([^/]+?)(?:\.git)?/?$',
        r'^git@github\.com:([^/]+)/([^/]+?)(?:\.git)?/?$',
        r'^ssh://git@github\.com/([^/]+)/([^/]+?)(?:\.git)?/?$',
    )
    for pattern in patterns:
        match = re.match(pattern, raw, flags=re.I)
        if match:
            owner, repo = match.group(1), match.group(2)
            repo = repo.removesuffix('.git')
            if owner and repo and '/' not in repo:
                return (owner.lower() + '/' + repo.lower())
    return None


def _git_config_path(repo):
    git = Path(repo) / '.git'
    try:
        if git.is_file():
            line = git.read_text(encoding='utf-8', errors='replace').strip()
            if line.lower().startswith('gitdir:'):
                gitdir = Path(line.split(':', 1)[1].strip())
                if not gitdir.is_absolute():
                    gitdir = (Path(repo) / gitdir).resolve()
            else:
                return None
        elif git.is_dir():
            gitdir = git
        else:
            return None
        commondir = gitdir / 'commondir'
        if commondir.is_file():
            common = Path(commondir.read_text(encoding='utf-8', errors='replace').strip())
            if not common.is_absolute():
                common = (gitdir / common).resolve()
            return common / 'config'
        return gitdir / 'config'
    except OSError:
        return None


def is_linked_worktree(repo):
    return (Path(repo) / '.git').is_file()


def git_remote_urls(repo):
    config = _git_config_path(repo)
    if config is None or not config.is_file():
        return []
    try:
        text = config.read_text(encoding='utf-8', errors='replace')
    except OSError:
        return []
    urls = []
    for match in re.finditer(r'^\s*url\s*=\s*(.+?)\s*$', text, flags=re.M | re.I):
        urls.append(match.group(1).strip())
    return urls


def matching_github_slugs(repo, catalog):
    if not catalog:
        return []
    found = []
    for url in git_remote_urls(repo):
        slug = parse_github_remote(url)
        if slug and slug in catalog and slug not in found:
            found.append(slug)
    return found


def load_github_cache(path):
    if path is None:
        return None
    path = Path(path)
    try:
        if not path.is_file():
            return None
        data = json.loads(path.read_text(encoding='utf-8'))
        rows = data.get('repos') if isinstance(data, dict) else data
        if not isinstance(rows, list):
            return None
        return {str(item).lower() for item in rows if isinstance(item, str) and '/' in item}
    except (OSError, ValueError, TypeError):
        return None


def save_github_cache(path, catalog):
    if path is None:
        return
    path = Path(path)
    body = (json.dumps({'repos': sorted(catalog), 'fetched_at': int(time.time())}, indent=2) + '\n').encode()
    tmp = path.with_name(path.name + '.tmp')
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    try:
        os.write(fd, body)
        os.fsync(fd)
    finally:
        os.close(fd)
    os.replace(tmp, path)
    os.chmod(path, 0o600)


def fetch_github_catalog(cache_path=None, gh_binary=None, timeout=90):
    """Load GitHub repos the operator can access via gh. Never logs remotes or tokens."""
    cached = load_github_cache(cache_path)
    command = gh_binary or os.environ.get('OCEAN_GH') or '/opt/homebrew/bin/gh'
    if not command or not Path(command).is_file():
        which = shutil_which('gh')
        command = which or command
    try:
        completed = subprocess.run(
            [command, 'api', '--paginate',
             'user/repos?per_page=100&affiliation=owner,collaborator,organization_member'],
            capture_output=True, timeout=timeout, check=False, text=True,
        )
    except (OSError, subprocess.TimeoutExpired, FileNotFoundError):
        if cached is not None:
            return cached
        raise Refused('github catalog is unavailable')
    if completed.returncode != 0:
        if cached is not None:
            return cached
        raise Refused('github catalog is unavailable')
    try:
        rows = json.loads(completed.stdout or '[]')
    except ValueError:
        if cached is not None:
            return cached
        raise Refused('github catalog is unavailable')
    if not isinstance(rows, list):
        if cached is not None:
            return cached
        raise Refused('github catalog is unavailable')
    catalog = set()
    for row in rows:
        if isinstance(row, dict) and isinstance(row.get('full_name'), str) and '/' in row['full_name']:
            catalog.add(row['full_name'].lower())
    if not catalog and cached is not None:
        return cached
    try:
        save_github_cache(cache_path, catalog)
    except OSError:
        pass
    return catalog


def shutil_which(name):
    for folder in os.environ.get('PATH', '').split(os.pathsep):
        candidate = Path(folder) / name
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return str(candidate)
    return None


def _github_base_name(slug, name_counts):
    repo = slug.split('/', 1)[1]
    if name_counts.get(repo, 0) > 1 or not WORKSPACE_NAME_RE.fullmatch(repo):
        return slug
    return repo


def _worktree_suffix(path):
    name = sanitize_relpath(Path(path).name) or 'worktree'
    return name


def assign_github_names(entries, max_workspaces, max_worktrees_per_repo=MAX_WORKTREES_PER_REPO):
    """entries: list of (path, slug, is_worktree). Prefer the main checkout for each slug."""
    by_slug = {}
    for path, slug, is_worktree in entries:
        by_slug.setdefault(slug, []).append((path, is_worktree))
    name_counts = {}
    for slug in by_slug:
        repo = slug.split('/', 1)[1]
        name_counts[repo] = name_counts.get(repo, 0) + 1
    result = {}
    used = set()
    # Stable slug order
    for slug in sorted(by_slug):
        rows = by_slug[slug]
        mains = sorted(path for path, worktree in rows if not worktree)
        worktrees = sorted(path for path, worktree in rows if worktree)
        if not mains and worktrees:
            mains = [worktrees.pop(0)]
        elif len(mains) > 1:
            # Prefer the shortest path as the main checkout; extras are suffixes.
            mains.sort(key=lambda item: (len(Path(item).parts), item))
            worktrees = mains[1:] + worktrees
            mains = [mains[0]]
        worktrees = worktrees[:max_worktrees_per_repo]
        base = _github_base_name(slug, name_counts)
        if base not in used and WORKSPACE_NAME_RE.fullmatch(base):
            result[base] = mains[0]
            used.add(base)
        else:
            prefixed = slug
            if prefixed not in used and WORKSPACE_NAME_RE.fullmatch(prefixed):
                result[prefixed] = mains[0]
                used.add(prefixed)
                base = prefixed
            else:
                continue
        if len(result) >= max_workspaces:
            break
        for path in worktrees:
            if len(result) >= max_workspaces:
                break
            suffix = _worktree_suffix(path)
            name = base + '/' + suffix
            if name in used or not WORKSPACE_NAME_RE.fullmatch(name):
                digest = hashlib.sha256(path.encode()).hexdigest()[:8]
                name = base + '/' + suffix + '-' + digest
            if name in used or not WORKSPACE_NAME_RE.fullmatch(name):
                continue
            result[name] = path
            used.add(name)
    return result


def discover_git_repos(root, limit):
    """Yield resolved git repositories under root, without leaving it."""
    found = []
    visited = 0
    for dirpath, dirnames, _filenames in os.walk(root, topdown=True, followlinks=False):
        visited += 1
        if visited > MAX_DISCOVERY_DIRS or len(found) >= limit:
            dirnames[:] = []
            break
        try:
            depth = len(Path(dirpath).resolve(strict=False).relative_to(root).parts)
        except ValueError:
            dirnames[:] = []
            continue
        current = Path(dirpath)
        if current.is_symlink():
            dirnames[:] = []
            continue
        # A git working tree is one grant; do not spend the walk budget inside it.
        if (current / '.git').exists():
            dirnames[:] = []
            try:
                resolved = current.resolve(strict=True)
            except OSError:
                continue
            if resolved.is_dir() and _inside(resolved, root):
                found.append(resolved)
                if len(found) >= limit:
                    break
            continue
        keep = []
        if depth < MAX_DISCOVERY_DEPTH:
            for name in dirnames:
                child = Path(dirpath) / name
                lowered = name.lower()
                if (name.startswith('.') or lowered in SKIP_DIR_NAMES or child.is_symlink()
                        or lowered.endswith(BUNDLE_DIR_SUFFIXES) or _forbidden_scan_path(child)):
                    continue
                keep.append(name)
        dirnames[:] = keep
    return found


def _most_specific_root(path, roots):
    matches = [(name, root) for name, root in roots.items() if _inside(path, root)]
    if not matches:
        return None
    matches.sort(key=lambda item: len(str(item[1])), reverse=True)
    return matches[0]


def build_workspace_map(workspaces, workspace_roots=None, max_workspaces=MAX_WORKSPACES,
                        github_discovery=False, github_catalog=None):
    if type(max_workspaces) is not int or not 1 <= max_workspaces <= MAX_WORKSPACES:
        raise Refused('invalid workspace capacity')
    if workspaces is None:
        workspaces = {}
    if not isinstance(workspaces, dict):
        raise Refused('configure explicit workspace grants or workspace roots')
    explicit = {}
    for name, value in workspaces.items():
        key = workspace_name(name)
        if key in explicit:
            raise Refused('invalid workspace grant')
        explicit[key] = str(_resolved_dir(value))
    if len(explicit) > max_workspaces:
        raise Refused('configure at most %s workspace grants' % max_workspaces)

    roots = {}
    if workspace_roots is not None:
        if not isinstance(workspace_roots, dict):
            raise Refused('invalid workspace root')
        for name, value in workspace_roots.items():
            key = root_name(name)
            if key in roots:
                raise Refused('invalid workspace root')
            resolved = _resolved_dir(value)
            if _forbidden_scan_path(resolved):
                continue
            roots[key] = resolved

    discovered = []
    explicit_paths = set(explicit.values())
    remaining = max(0, max_workspaces - len(explicit))
    seen_paths = set(explicit_paths)
    if roots and remaining:
        # Walk every root, then assign each repo to the most specific root.
        pool = []
        per_root = remaining + len(explicit)  # generous per-root scan; cap later
        for name, root in roots.items():
            for repo in discover_git_repos(root, min(MAX_WORKSPACES, per_root)):
                pool.append(repo)
        for repo in pool:
            path = str(repo)
            if path in seen_paths:
                continue
            assigned = _most_specific_root(repo, roots)
            if assigned is None:
                continue
            rname, rpath = assigned
            try:
                rel_raw = repo.relative_to(rpath)
            except ValueError:
                continue
            # A root that is itself a repository is grantable under the root name.
            rel = rname if rel_raw == Path('.') else sanitize_relpath(str(rel_raw))
            if not rel:
                continue
            seen_paths.add(path)
            discovered.append((rname, rel, path))

    if github_discovery:
        catalog = set(github_catalog or ())
        github_entries = []
        seen_github = set()
        # Explicit grants survive only when they resolve to a matching GitHub checkout.
        for path in list(dict.fromkeys(list(explicit.values()) + [item[2] for item in discovered])):
            if path in seen_github:
                continue
            slugs = matching_github_slugs(path, catalog)
            if not slugs:
                continue
            seen_github.add(path)
            github_entries.append((path, slugs[0], is_linked_worktree(path)))
        result = assign_github_names(github_entries, max_workspaces)
        if not result:
            raise Refused('configure at least one workspace grant or a workspace root with repositories')
        return result

    discovered.sort(key=lambda item: (item[0], item[1], item[2]))
    bare_counts = {}
    for _root, rel, _path in discovered:
        bare_counts[rel] = bare_counts.get(rel, 0) + 1

    result = dict(explicit)
    used = set(result)
    for rname, rel, path in discovered:
        if len(result) >= max_workspaces:
            break
        prefixed = rname + '/' + rel
        if bare_counts.get(rel, 0) == 1 and rel not in used:
            name = rel
        else:
            name = prefixed
        if name in used:
            if prefixed not in used:
                name = prefixed
            else:
                continue
        if not WORKSPACE_NAME_RE.fullmatch(name):
            continue
        used.add(name)
        result[name] = path

    if not result:
        raise Refused('configure at least one workspace grant or a workspace root with repositories')
    return result


class Daemon:
    def __init__(self, origin='http://127.0.0.1:4780'):
        u = urllib.parse.urlsplit(origin)
        if (u.scheme != 'http' or u.hostname not in ('127.0.0.1', '::1') or
                u.username is not None or u.password is not None or u.path not in ('', '/') or u.query or u.fragment):
            raise Refused('daemon must be a numeric loopback HTTP origin')
        if u.port is not None and not 1 <= u.port <= 65535:
            raise Refused('invalid daemon port')
        self.origin = origin.rstrip('/')
        class NoRedirect(urllib.request.HTTPRedirectHandler):
            def redirect_request(self, *args, **kwargs):
                return None
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())

    def request(self, method, path, body=None):
        if not path.startswith('/v1/') and path != '/health':
            raise Refused('unsupported daemon route')
        data = canonical(body).encode() if body is not None else None
        req = urllib.request.Request(self.origin + path, data=data, method=method,
                                     headers={'Accept': 'application/json', 'Content-Type': 'application/json'})
        try:
            with self.opener.open(req, timeout=12) as response:
                raw = response.read(MAX_REPLY + 1)
            if len(raw) > MAX_REPLY:
                raise Refused('daemon response exceeds limit')
            result = json.loads(raw)
            if not isinstance(result, dict):
                raise Refused('invalid daemon response')
            return result
        except (urllib.error.URLError, http.client.HTTPException, OSError, ValueError):
            raise Refused('daemon request failed; outcome may be unknown') from None


@contextmanager
def custody(root):
    """One gateway writer on a separate private local state root, never plugin state."""
    root = Path(root).absolute()
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    directory = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    lock = None
    try:
        info = os.fstat(directory)
        if info.st_uid != os.getuid() or stat.S_IMODE(info.st_mode) != 0o700:
            raise Refused('state root must be an owned private directory')
        lock = os.open('.gateway.lock', os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600, dir_fd=directory)
        info = os.fstat(lock)
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise Refused('unsafe gateway lock')
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise Refused('another gateway owns this state root') from None
        path = root / 'control.sqlite3'
        try:
            fd = os.open('control.sqlite3', os.O_RDWR | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=directory)
            os.close(fd)
        except FileExistsError:
            pass
        fd = os.open('control.sqlite3', os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
        try:
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_nlink != 1 or info.st_mode & 0o077:
                raise Refused('unsafe gateway database')
        finally:
            os.close(fd)
        yield path
    finally:
        if lock is not None:
            os.close(lock)
        os.close(directory)


class Store:
    def __init__(self, path, max_tasks=None, max_operations=None):
        if max_tasks is None:
            max_tasks = DEFAULT_MAX_TASKS
        if max_operations is None:
            max_operations = DEFAULT_MAX_OPERATIONS
        if type(max_tasks) is not int or type(max_operations) is not int or not 1 <= max_tasks <= 100000 or not 1 <= max_operations <= 1000000:
            raise Refused('invalid retention limits')
        self.max_tasks = max_tasks
        self.max_operations = max_operations
        self.db = sqlite3.connect(path, check_same_thread=False)
        self.db.row_factory = sqlite3.Row
        self.db.execute('PRAGMA journal_mode=DELETE')
        self.db.execute('PRAGMA synchronous=FULL')
        self.db.execute('PRAGMA max_page_count=%d' % MAX_PAGE_COUNT)
        self.db.executescript('''
          CREATE TABLE IF NOT EXISTS jobs (
            id TEXT PRIMARY KEY, workspace TEXT NOT NULL, model TEXT NOT NULL,
            session_id TEXT, request_id TEXT, token TEXT NOT NULL,
            status TEXT NOT NULL, started REAL NOT NULL, deadline REAL NOT NULL,
            output TEXT, last_error TEXT, prompt_hash TEXT, message_id TEXT, prompt TEXT);
          CREATE TABLE IF NOT EXISTS operations (
            key TEXT PRIMARY KEY, digest TEXT NOT NULL, job_id TEXT NOT NULL,
            state TEXT NOT NULL, reply TEXT);
        ''')
        have = {row['name'] for row in self.db.execute('PRAGMA table_info(jobs)')}
        with self.db:
            for column in ('message_id','prompt'):
                if column not in have:
                    self.db.execute('ALTER TABLE jobs ADD COLUMN %s TEXT' % column)
        # A previous process could have died after dispatch but before its ACK.
        with self.db:
            self.db.execute("UPDATE jobs SET status='unresolved' WHERE status='dispatching'")

    def job(self, key):
        row = self.db.execute('SELECT * FROM jobs WHERE id=?', (identifier(key),)).fetchone()
        if row is None:
            raise Refused('task is not owned by this gateway')
        return dict(row)

    def jobs(self):
        return [dict(row) for row in self.db.execute('SELECT * FROM jobs ORDER BY started DESC')]

    def update(self, key, **values):
        allowed = {'status', 'session_id', 'request_id', 'token', 'model', 'started', 'deadline', 'output', 'last_error', 'message_id', 'prompt'}
        if not values or not set(values) <= allowed:
            raise Refused('invalid state update')
        with self.db:
            self.db.execute('UPDATE jobs SET ' + ','.join(k+'=?' for k in values) + ' WHERE id=?', (*values.values(), key))

    def replay(self, key, digest):
        row = self.db.execute('SELECT * FROM operations WHERE key=?', (key,)).fetchone()
        if row is None:
            return None
        if row['digest'] != digest:
            raise Refused('operation key was already used for different arguments')
        if row['reply']:
            return json.loads(row['reply'])
        return {'task_id': row['job_id'], 'status': 'unresolved', 'retry_dispatch': False}

    def reserve(self, key, digest, job, new):
        if self.db.execute('SELECT count(*) FROM operations').fetchone()[0] >= self.max_operations:
            raise Refused('operation retention limit reached; operator maintenance required')
        with self.db:
            if new:
                if self.db.execute('SELECT count(*) FROM jobs').fetchone()[0] >= self.max_tasks:
                    raise Refused('task retention limit reached; operator maintenance required')
                self.db.execute('INSERT INTO jobs (id,workspace,model,session_id,request_id,token,status,started,deadline,output,last_error,prompt_hash,message_id,prompt) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)', tuple(job[k] for k in
                                ('id','workspace','model','session_id','request_id','token','status','started','deadline','output','last_error','prompt_hash','message_id','prompt')))
            else:
                self.db.execute("UPDATE jobs SET status='dispatching', request_id=NULL, token=?, model=?, started=?, deadline=?, prompt_hash=?, output=NULL, last_error=NULL, message_id=?, prompt=? WHERE id=?",
                                (job['token'],job['model'],job['started'],job['deadline'],job['prompt_hash'],job['message_id'],job['prompt'],job['id']))
            self.db.execute('INSERT INTO operations VALUES (?,?,?,?,NULL)', (key,digest,job['id'],'attempting'))

    def finish_operation(self, key, reply):
        with self.db:
            self.db.execute("UPDATE operations SET state='recorded',reply=? WHERE key=?", (canonical(reply),key))


class Controller:
    def __init__(self, daemon, store, workspaces, agent=None, models=None, native_helper=None,
                 workspace_roots=None, max_active_tasks=None, allow_shared_workspace=None,
                 max_workspaces=None, github_discovery=False, github_catalog=None,
                 github_cache=None, github_command=None, github_refresh_seconds=0):
        if max_active_tasks is None:
            max_active_tasks = DEFAULT_MAX_ACTIVE
        if allow_shared_workspace is None:
            allow_shared_workspace = DEFAULT_ALLOW_SHARED
        if max_workspaces is None:
            max_workspaces = MAX_WORKSPACES
        if type(max_active_tasks) is not int or not 1 <= max_active_tasks <= 256:
            raise Refused('invalid max_active_tasks')
        if type(allow_shared_workspace) is not bool:
            raise Refused('invalid allow_shared_workspace')
        if type(github_discovery) is not bool:
            raise Refused('invalid github_discovery')
        if github_refresh_seconds is None:
            github_refresh_seconds = DEFAULT_GITHUB_REFRESH if github_discovery else 0
        if type(github_refresh_seconds) is not int or not 0 <= github_refresh_seconds <= 86400:
            raise Refused('invalid github_refresh_seconds')
        self._explicit_workspaces = workspaces or {}
        self._workspace_roots = workspace_roots
        self._max_workspaces = max_workspaces
        self.github_discovery = github_discovery
        self.github_cache = Path(github_cache) if github_cache is not None else None
        self.github_command = github_command
        self.github_refresh_seconds = github_refresh_seconds
        self._github_catalog = set(github_catalog) if github_catalog is not None else None
        self.max_active_tasks = max_active_tasks
        self.allow_shared_workspace = allow_shared_workspace
        self.daemon, self.store = daemon, store
        self.agent = text(agent, 100) if agent is not None else None
        self.allowed_models = set(models) if models is not None else None
        self.native_helper = self._helper(native_helper) if native_helper is not None else None
        self.lock = threading.RLock()
        self.stopped = threading.Event()
        self.refresh_event = threading.Event()
        self.workspaces = self._build_workspaces()

    def _catalog(self, refresh=False):
        if not self.github_discovery:
            return None
        if self._github_catalog is not None and not refresh:
            return self._github_catalog
        # Tests may inject a catalog without a gh binary or cache path.
        if refresh and self.github_command is None and self.github_cache is None and self._github_catalog is not None:
            return self._github_catalog
        catalog = fetch_github_catalog(self.github_cache, self.github_command)
        self._github_catalog = catalog
        return catalog

    def _build_workspaces(self, refresh_catalog=False):
        return build_workspace_map(
            self._explicit_workspaces, self._workspace_roots, self._max_workspaces,
            github_discovery=self.github_discovery,
            github_catalog=self._catalog(refresh=refresh_catalog) if self.github_discovery else None,
        )

    def refresh_workspaces(self):
        rebuilt = self._build_workspaces(refresh_catalog=True)
        with self.lock:
            if self.store is not None:
                for job in self.store.jobs():
                    name = job.get('workspace')
                    if job.get('status') in ACTIVE and name in self.workspaces and name not in rebuilt:
                        rebuilt[name] = self.workspaces[name]
            self.workspaces = rebuilt
        return {'workspaces': sorted(self.workspaces)}

    def _capacity(self, workspace, active):
        if len(active) >= self.max_active_tasks:
            raise Refused('gateway capacity reached')
        if not self.allow_shared_workspace and any(self.workspaces.get(j['workspace'])==self.workspaces[workspace] for j in active):
            raise Refused('workspace already occupied')

    @staticmethod
    def _helper(value):
        if not isinstance(value,str) or not Path(value).is_absolute():
            raise Refused('native helper must be an explicit absolute executable')
        path=Path(value)
        info=path.lstat()
        if not stat.S_ISREG(info.st_mode) or info.st_uid!=os.getuid() or info.st_nlink!=1 or info.st_mode & 0o022 or not os.access(path,os.X_OK):
            raise Refused('unsafe native helper executable')
        return str(path)

    def native_submit(self,args):
        if self.native_helper is None:
            raise Refused('native helper is not enabled by operator')
        helper=self._helper(self.native_helper)
        engine=args.get('engine')
        mode=args.get('mode','edit')
        if engine not in ('grok-build','cursor') or mode not in ('ask','edit'):
            raise Refused('unknown native engine or mode')
        workspace=workspace_name(args.get('workspace'))
        if workspace not in self.workspaces: raise Refused('workspace is not granted')
        instruction=text(args.get('instruction'),8000)
        if len(instruction.encode('utf-8'))>8000 or '\0' in instruction or instruction.lstrip().startswith('-'):
            raise Refused('native instruction exceeds byte budget or is not a safe positional prompt')
        timeout=args.get('timeout_seconds',120)
        if type(timeout) is not int or not 5<=timeout<=240:
            raise Refused('native timeout must be 5 through 240 seconds')
        marker='OCEAN_NATIVE_INPUT_'+hashlib.sha256(instruction.encode()).hexdigest()
        command=shlex.join([helper,'run','--engine',engine,'--cwd',self.workspaces[workspace],
                            '--timeout-seconds',str(timeout),'--mode',mode])
        prompt=('Invoke the installed native coding-engine adapter once using the existing Bash tool. '
                'Do not execute the nested task yourself or retry an uncertain native invocation. '
                'Allow the Bash call '+str(timeout+15)+' seconds. Native host trust/approval/auth remain native-owned; '
                'do not add bypass flags or edit host configuration to get past a refusal. '
                'Report the helper JSON facts and distinguish process exit from verified task completion.\n\n'
                +command+" <<'"+marker+"'\n"+instruction+'\n'+marker)
        # This is an ordinary Ocean turn, never direct native execution by MCP.
        return self.submit({'workspace':workspace,'model':args.get('controller_model'),
                            'instruction':prompt,'operation_key':args.get('operation_key'),
                            'timeout_seconds':timeout+30})

    @staticmethod
    def public(job):
        result = {k: job[k] for k in ('workspace','model','session_id','request_id','status','started','deadline','output','last_error')}
        result['task_id'] = job['id']
        return result

    def models(self):
        catalog = self.daemon.request('GET','/v1/models')
        # Qualified routes preserve provider/subscription selection. An empty
        # authoritative route catalog must never fall back to legacy aliases.
        rows = catalog['routes'] if 'routes' in catalog else catalog.get('models')
        if not isinstance(rows, list) or len(rows) > 512:
            raise Refused('invalid model catalog')
        result = []
        for row in rows:
            if isinstance(row, dict) and isinstance(row.get('id'), str) and row.get('ready') is True:
                if self.allowed_models is None or row['id'] in self.allowed_models:
                    result.append({k: row[k] for k in ('id','provider','label','ready') if k in row})
        return {'models': result}

    def _model(self, model):
        model = text(model, 200)
        if model not in {row['id'] for row in self.models()['models']}:
            raise Refused('model is not an available granted Ocean route')
        return model

    def _operation(self, args):
        key = text(args.get('operation_key'), 128)
        if not re.fullmatch(r'[A-Za-z0-9_.:-]+', key):
            raise Refused('invalid operation key')
        return key, hashlib.sha256(canonical(args).encode()).hexdigest()

    def _scope_session(self,job):
        response=self.daemon.request('GET','/v1/agent/sessions/'+identifier(job['session_id']))
        session=response.get('session')
        if response.get('ok') is not True or not isinstance(session,dict) or session.get('id')!=job['session_id'] or session.get('cwd')!=self.workspaces.get(job['workspace']):
            raise Refused('session is no longer in its granted workspace')

    def _output(self, job):
        try:
            data = self.daemon.request('GET','/v1/sessions/'+identifier(job['session_id'])+'?cwd='+urllib.parse.quote(self.workspaces[job['workspace']],safe=''))
            session = data.get('session',{})
            if not isinstance(session,dict): return None
            rows = session.get('transcript',[])
            if not isinstance(rows,list): return None
            # A user row with neither text nor images is a note from the runtime, not a prompt.
            rows = [r for r in rows if isinstance(r,dict) and (r.get('role')!='user' or r.get('text') or r.get('images'))]
            newest_user = next((r for r in reversed(rows) if r.get('role')=='user'),None)
            if not job.get('prompt_hash') or not newest_user or not isinstance(newest_user.get('text'),str) or hashlib.sha256(newest_user['text'].encode()).hexdigest()!=job['prompt_hash'] or type(newest_user.get('timestamp_ms')) is not int or newest_user['timestamp_ms']<int(job['started']*1000):
                return None
            for row in reversed(rows):
                if row.get('role') == 'user': return None
                if row.get('role') == 'assistant' and isinstance(row.get('text'),str) and row['text'].strip():
                    raw = row['text'].strip().encode()
                    return raw[:12000].decode(errors='ignore') + ('\n[output truncated]' if len(raw)>12000 else '')
        except (Refused, ValueError, TypeError):
            return None
        return None

    def refresh(self, key):
        with self.lock:
            job = self.store.job(key)
            if job['status'] not in ACTIVE:
                if job['output'] is None and job['session_id']:
                    self.store.update(job['id'],output=self._output(job))
                return self.public(self.store.job(key))
            if job['status'] in {'dispatching','unresolved'} and not job['request_id']:
                if job.get('message_id') and job.get('prompt') is not None:
                    return self._redispatch(job)
                return self.public(job)
            rows = self.daemon.request('GET','/v1/requests').get('requests')
            if not isinstance(rows,list) or not all(isinstance(r,dict) for r in rows):
                raise Refused('invalid daemon request registry')
            row = next((r for r in rows if r.get('request_id')==job['request_id']),None)
            if row is None:
                if time.time()-job['started'] < 10:
                    return self.public(job)
                self.store.update(job['id'],status='lost',output=self._output(job),last_error='daemon no longer tracks this exact request; no retry dispatched')
            else:
                if row.get('session_id') != job['session_id'] or row.get('state') not in STATE_MAP:
                    raise Refused('daemon request identity or state mismatch')
                state = STATE_MAP[row['state']]
                fields = {'status':state}
                if state not in ACTIVE:
                    fields['output'] = self._output(job)
                self.store.update(job['id'],**fields)
            return self.public(self.store.job(key))

    def _payload(self, job):
        payload = {'prompt':job['prompt'],'cwd':self.workspaces[job['workspace']],'model_id':job['model'],
                   'client_type':'grokbot','decision_token':job['token'],'advisor':{'enabled':False},
                   'message_id':job['message_id']}
        if job['session_id']: payload['session_id']=job['session_id']
        if self.agent: payload['agent']=self.agent
        return payload

    def _post(self, job):
        # The daemon answers a repeated message_id with the first turn and starts nothing new.
        try:
            job['message_id'] = identifier(job['message_id'])
        except Refused:
            # A stored id that is not a UUID was never accepted by the daemon; persist a fresh valid one before posting.
            job['message_id'] = str(uuid.uuid4())
            self.store.update(job['id'], message_id=job['message_id'])
        response = self.daemon.request('POST','/v1/agent/turns',self._payload(job))
        if response.get('ok') is not True:
            raise Refused('dispatch not acknowledged')
        turn = identifier(response.get('turn_id'))
        session = identifier(response.get('session_id'))
        if job['session_id'] and session != job['session_id']:
            raise Refused('dispatch session mismatch')
        self.store.update(job['id'],status='running',request_id=turn,session_id=session,prompt=None,last_error=None)

    def _redispatch(self, job):
        try:
            if job['workspace'] not in self.workspaces:
                raise Refused('workspace is not granted')
            self._post(job)
        except (Refused, OSError, sqlite3.Error):
            return self.public(job)
        return self.public(self.store.job(job['id']))

    def submit(self, args, followup=False):
        with self.lock:
            key,digest = self._operation(args)
            # Include operation kind: an identical key cannot cross tool boundaries.
            digest = hashlib.sha256((str(followup)+digest).encode()).hexdigest()
            replay = self.store.replay(key,digest)
            if replay is not None: return replay
            instruction = text(args.get('instruction'))
            if followup:
                current = self.store.job(args.get('task_id'))
                self.refresh(current['id'])
                current = self.store.job(current['id'])
                if current['status'] in ACTIVE or not current['session_id']:
                    raise Refused('task is still active or its dispatch is unresolved')
                self._scope_session(current)
                workspace = current['workspace']
                model = self._model(args.get('model') or current['model'])
            else:
                workspace = workspace_name(args.get('workspace'))
                current = None
                model = self._model(args.get('model'))
            if workspace not in self.workspaces:
                raise Refused('workspace is not granted')
            timeout = args.get('timeout_seconds',600)
            if type(timeout) is not int or not 30 <= timeout <= 1800:
                raise Refused('timeout must be 30 through 1800 seconds')
            for other in self.store.jobs():
                if other['status'] in ACTIVE and (other['status'] not in {'unresolved','dispatching'} or other['request_id'] or other.get('message_id')):
                    try: self.refresh(other['id'])
                    except Refused: pass
            active = [j for j in self.store.jobs() if j['status'] in ACTIVE]
            self._capacity(workspace, active)
            if self.agent:
                response = self.daemon.request('GET','/v1/agents/'+urllib.parse.quote(self.agent,safe=''))
                if response.get('ok') is not True or not isinstance(response.get('agent'),dict):
                    raise Refused('configured controller agent does not resolve')
            now = time.time()
            job_id = current['id'] if current else str(uuid.uuid4())
            job = {'id':job_id,'workspace':workspace,'model':model,
                   'session_id':current['session_id'] if current else None,'request_id':None,'token':secrets.token_urlsafe(48),
                   'status':'dispatching','started':now,'deadline':now+timeout,'output':None,'last_error':None,'prompt_hash':hashlib.sha256(instruction.encode()).hexdigest(),
                   # Stable per dispatch: a follow-up re-dispatches the same job under its own operation key.
                   'message_id':str(uuid.uuid5(MESSAGE_ID_NAMESPACE,job_id+':'+key)),'prompt':instruction}
            self.store.reserve(key,digest,job,not followup)
            try:
                self._post(job)
                result = self.public(self.store.job(job['id']))
                self.store.finish_operation(key,result)
                return result
            except (Refused, OSError, sqlite3.Error):
                self.store.update(job['id'],status='unresolved',last_error='dispatch outcome unknown; do not retry with a new operation key')
                return {'task_id':job['id'],'status':'unresolved','retry_dispatch':False}

    def cancel(self, key):
        with self.lock:
            self.refresh(key)
            job = self.store.job(key)
            if job['status'] == 'cancelling' or job['status'] not in ACTIVE:
                return self.public(job)
            if not job['request_id'] or job['status'] in {'unresolved','dispatching'}:
                raise Refused('cannot cancel an unidentified dispatch; operator reconciliation required')
            self._scope_session(job)
            reply = self.daemon.request('POST','/v1/requests/'+identifier(job['request_id'])+'/cancel',{})
            if reply.get('ok') is True and reply.get('request_id')==job['request_id'] and reply.get('state')=='cancelling':
                self.store.update(job['id'],status='cancelling')
            elif reply.get('ok') is False:
                self.refresh(key)
            else:
                raise Refused('cancellation not acknowledged; state unchanged')
            return self.public(self.store.job(key))

    def steer(self,args):
        with self.lock:
            key,digest = self._operation(args)
            digest = hashlib.sha256(('steer'+digest).encode()).hexdigest()
            replay = self.store.replay(key,digest)
            if replay is not None: return replay
            job = self.store.job(args.get('task_id'))
            self.refresh(job['id'])
            job = self.store.job(job['id'])
            if job['status'] not in {'running','waiting_for_permission','queued'}:
                raise Refused('no tracked running turn to steer')
            self._scope_session(job)
            message = text(args.get('instruction'),12000)
            with self.store.db:
                if self.store.db.execute('SELECT count(*) FROM operations').fetchone()[0]>=self.store.max_operations:
                    raise Refused('operation retention limit reached')
                self.store.db.execute('INSERT INTO operations VALUES (?,?,?,?,NULL)',(key,digest,job['id'],'attempting'))
            try:
                reply = self.daemon.request('POST','/v1/agent/sessions/'+identifier(job['session_id'])+'/steer',{'text':message})
                if reply.get('ok') is not True or not isinstance(reply.get('steer_id'),str):
                    raise Refused('steering not acknowledged')
                result = {'task_id':job['id'],'status':'steering_accepted','consumed':False}
                self.store.finish_operation(key,result)
                return result
            except Refused:
                return {'task_id':job['id'],'status':'steering_outcome_unknown','retry_dispatch':False}

    def permissions(self,key):
        with self.lock:
            job = self.store.job(key)
            self._scope_session(job)
            rows = self.daemon.request('GET','/v1/permissions').get('permissions')
            if not isinstance(rows,list): raise Refused('invalid permission registry')
            return {'task_id':job['id'],'permissions':[{'permission_id':r.get('permission_id'),'tool':r.get('tool')}
                    for r in rows if isinstance(r,dict) and r.get('request_id')==job['request_id'] and r.get('session_id')==job['session_id']],
                    'approval':'operator only; use local approve command, not a model tool'}

    def sessions(self):
        rows = self.daemon.request('GET','/v1/agent/sessions').get('sessions')
        if not isinstance(rows,list) or len(rows)>10000:
            raise Refused('invalid session catalog')
        result=[]
        for row in rows:
            if not isinstance(row,dict) or not isinstance(row.get('cwd'),str): continue
            matches=[name for name,path in self.workspaces.items() if row['cwd']==path]
            if matches:
                try: sid=identifier(row.get('id'))
                except Refused: continue
                result.append({'session_id':sid,'workspace':matches[0],'title':str(row.get('title',''))[:200]})
                if len(result)>=200: break
        return {'sessions':result,'limit':200}

    def attach(self,args):
        with self.lock:
            sid=identifier(args.get('session_id'))
            workspace=workspace_name(args.get('workspace'))
            if workspace not in self.workspaces: raise Refused('workspace is not granted')
            if not any(r['session_id']==sid and r['workspace']==workspace for r in self.sessions()['sessions']):
                raise Refused('session is outside granted workspace catalog')
            for job in self.store.jobs():
                if job['session_id']==sid: return self.public(job)
            rows=self.daemon.request('GET','/v1/requests').get('requests')
            if not isinstance(rows,list) or not all(isinstance(r,dict) for r in rows):
                raise Refused('invalid request registry')
            live=[r for r in rows if r.get('session_id')==sid and STATE_MAP.get(r.get('state')) in ACTIVE]
            if len(live)>1: raise Refused('ambiguous live session requests')
            active=[j for j in self.store.jobs() if j['status'] in ACTIVE]
            if live:
                self._capacity(workspace, active)
            now=time.time()
            job={'id':str(uuid.uuid4()),'workspace':workspace,'model':'unselected',
                 'session_id':sid,'request_id':identifier(live[0]['request_id']) if live else None,
                 'token':'','status':STATE_MAP[live[0]['state']] if live else 'completed',
                 'started':now,'deadline':now+1800,'output':None,
                 'last_error':'attached session; original permission token is not owned by gateway','prompt_hash':None,
                 'message_id':None,'prompt':None}
            op='attach-'+job['id']
            self.store.reserve(op,hashlib.sha256(op.encode()).hexdigest(),job,True)
            reply=self.public(job)
            self.store.finish_operation(op,reply)
            return reply

    def invoke(self,name,args):
        if not isinstance(args,dict): raise Refused('invalid arguments')
        spec = next((item for item in tools(native_enabled=self.native_helper is not None) if item['name']==name),None)
        if spec is None or set(args)-set(spec['inputSchema']['properties']) or not set(spec['inputSchema']['required']) <= set(args):
            raise Refused('invalid tool arguments')
        with self.lock:
            if name=='ocean_native_task_start': return self.native_submit(args)
            if name=='ocean_models': return self.models()
            if name=='ocean_sessions': return self.sessions()
            if name=='ocean_session_attach': return self.attach(args)
            if name=='ocean_workspaces': return {'workspaces':sorted(self.workspaces)}
            if name=='ocean_task_start': return self.submit(args)
            if name=='ocean_task_continue': return self.submit(args,True)
            if name=='ocean_task_status': return self.refresh(args.get('task_id'))
            if name=='ocean_task_cancel': return self.cancel(args.get('task_id'))
            if name=='ocean_task_steer': return self.steer(args)
            if name=='ocean_task_permissions': return self.permissions(args.get('task_id'))
            if name=='ocean_tasks':
                return {'tasks':[{k:v for k,v in self.public(j).items() if k!='output'} for j in self.store.jobs()]}
        raise Refused('unknown control tool')

    def watchdog(self):
        while not self.stopped.wait(2):
            with self.lock:
                for job in self.store.jobs():
                    if job['status'] not in ACTIVE or (job['status'] in {'dispatching','unresolved'} and not job['request_id'] and not job.get('message_id')): continue
                    try:
                        if time.time()>=job['deadline']: self.cancel(job['id'])
                        else: self.refresh(job['id'])
                    except (Refused,sqlite3.Error,OSError):
                        # Observation failure never releases a slot or re-dispatches.
                        continue


def tools(native_enabled=False):
    definitions = [
        ('ocean_sessions','List existing session metadata only within explicit workspace grants.',{},[]),
        ('ocean_session_attach','Attach an authorized existing session for status, cancellation, steering and later continuation. Does not acquire original permission tokens.',{'workspace':{'type':'string'},'session_id':{'type':'string'}},['workspace','session_id']),
        ('ocean_models','List ready Ocean model routes; native CLI workers are not model routes.',{},[]),
        ('ocean_workspaces','List operator-granted workspace names, including repositories discovered under configured workspace roots.',{},[]),
        ('ocean_tasks','List this gateway operator\'s managed tasks.',{},[]),
        ('ocean_task_start','Start an ordinary Ocean session. Inherits Ocean tools and permission policy.',
         {'workspace':{'type':'string'},'model':{'type':'string'},'instruction':{'type':'string'},'operation_key':{'type':'string'},'timeout_seconds':{'type':'integer','minimum':30,'maximum':1800}},['workspace','model','instruction','operation_key']),
        ('ocean_task_continue','Continue a terminal managed session, optionally with another Ocean model.',
         {'task_id':{'type':'string'},'model':{'type':'string'},'instruction':{'type':'string'},'operation_key':{'type':'string'},'timeout_seconds':{'type':'integer','minimum':30,'maximum':1800}},['task_id','instruction','operation_key']),
        ('ocean_task_status','Read daemon-backed task state and bounded latest-turn output.',{'task_id':{'type':'string'}},['task_id']),
        ('ocean_task_cancel','Request cancellation; cancelling is not terminal confirmation.',{'task_id':{'type':'string'}},['task_id']),
        ('ocean_task_steer','Queue steering for the tracked running session; accepted does not mean consumed.',
         {'task_id':{'type':'string'},'instruction':{'type':'string'},'operation_key':{'type':'string'}},['task_id','instruction','operation_key']),
        ('ocean_task_permissions','List this task\'s pending permission metadata. No model-facing approval tool.',{'task_id':{'type':'string'}},['task_id']),
    ]
    if native_enabled:
        definitions.append(('ocean_native_task_start',
            'Ask an ordinary Ocean controller turn to invoke Grok Build or Cursor through the installed bounded CLI helper. This accepts a controller turn, not proven native-worker admission; host authentication/trust gates remain native-owned.',
            {'engine':{'type':'string','enum':['grok-build','cursor']},'workspace':{'type':'string'},
             'controller_model':{'type':'string'},'instruction':{'type':'string'},
             'operation_key':{'type':'string'},'mode':{'type':'string','enum':['ask','edit']},
             'timeout_seconds':{'type':'integer','minimum':5,'maximum':240}},
            ['engine','workspace','controller_model','instruction','operation_key']))
    return [{'name':name,'description':description,'inputSchema':{'type':'object','properties':properties,'required':required,'additionalProperties':False}}
            for name,description,properties,required in definitions]
