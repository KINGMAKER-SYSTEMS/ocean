"""What a change selects, and the workflow step that asks: which copy of the script, and which base commit."""
import importlib.util
import os
import pathlib
import re
import subprocess
import tempfile
import textwrap
import unittest
from unittest import mock

HERE = pathlib.Path(__file__).resolve().parent
os.chdir(HERE.parent)
spec = importlib.util.spec_from_file_location('scope', HERE / 'build-scope.py')
scope = importlib.util.module_from_spec(spec)
spec.loader.exec_module(scope)

PLATFORM = 'platform/ocean-os/crates'
SURFACE = 'apps/ocean-surface'


class Selection(unittest.TestCase):
    def assertSelects(self, path, *names):
        self.assertEqual({name for name, on in scope.build_scope([path]).items() if on}, set(names), path)

    def test_documents_select_nothing(self):
        for path in ('AGENTS.md', 'events.md', 'events/2026-01-01-0000-x.md', 'platform/ocean-os/docs/TEAM_ONBOARDING.md',
                     f'{SURFACE}/AGENTS.md', 'packages/ocean-agents/assistants/bonzai/profile.json'):
            self.assertSelects(path)

    def test_documents_are_searched_for_in_one_grep(self):
        searches = []
        with mock.patch.object(scope, 'links', return_value=set()), \
                mock.patch.object(scope, 'grep', side_effect=lambda *args: searches.append(args) or []):
            chosen = scope.build_scope([f'platform/ocean-os/docs/unread/{n}.md' for n in range(5)])
        self.assertEqual(len(searches), 1)
        self.assertFalse(any(chosen.values()))

    def test_markdown_inside_source_is_code(self):
        self.assertSelects(f'{PLATFORM}/ocean-agent/src/prompt.md', 'ocean')

    def test_a_document_that_a_test_reads_is_code(self):
        for path in ('ARCHITECTURE.md', 'OCEAN_RUNTIME_OPERATOR_GUIDE.md', 'OPERATIONS.md',    # by include_str!
                     'examples/agents/researcher/instructions.md'):           # by its folder
            self.assertSelects(f'platform/ocean-os/docs/{path}', 'ocean')
        self.assertSelects(f'{SURFACE}/docs/OCEAN_ROOMS_PRODUCT.md', 'surface')

    def test_components_are_independent(self):
        self.assertSelects(f'{PLATFORM}/ocean-agent/src/lib.rs', 'ocean')
        self.assertSelects(f'{SURFACE}/vscode-extension/package-lock.json', 'surface')
        self.assertSelects(f'{SURFACE}/crates/ocean-surface-ui/src/daemon.rs', 'surface')

    def test_what_the_other_component_links_selects_both(self):
        for path in (f'{PLATFORM}/ocean-providers/src/lib.rs',      # ocean-tauri
                     f'{PLATFORM}/ocean-observatory/src/lib.rs',    # the proxy
                     f'{PLATFORM}/ocean-core/src/speech.rs',        # the web client, by #[path]
                     f'{SURFACE}/crates/ocean-surface-proxy/src/lib.rs',  # the daemon's tests
                     f'{SURFACE}/extension/manifest.json'):         # the daemon, by include_str!
            self.assertSelects(path, 'ocean', 'surface')
        # by `workspace = true` in what Surface links
        self.assertSelects('platform/ocean-os/Cargo.toml', 'ocean', 'surface', 'mac')

    def test_what_may_differ_on_a_mac_selects_one(self):
        for path in ('crates/ocean-hands/src/lib.rs', 'crates/ocean-spawn/src/lib.rs', 'crates/ocean-walker/src/lib.rs', 'Cargo.lock',
                     'integrations/ocean-buddy/Package.swift'):
            self.assertIn('mac', {name for name, on in scope.build_scope([f'platform/ocean-os/{path}']).items() if on}, path)

    def test_daemon_source_that_only_surface_tests_read_needs_no_mac_build(self):
        # `surface-linux` runs those tests for either component.
        for path in ('src/event_adapter.rs', 'src/browser_stream.rs', 'tests/fixtures/room-wire/room_access.json'):
            self.assertSelects(f'{PLATFORM}/ocean-daemon/{path}', 'ocean')

    def test_workflow_and_shared_inputs_select_everything(self):
        for path in ('.github/workflows/ci.yml', '.github/build-scope.py', '.cargo/config.toml', 'Cargo.lock'):
            self.assertSelects(path, 'ocean', 'surface', 'installers', 'mac')

    def test_installer_folders_select_their_slow_tests(self):
        for folder in ('ops', 'deploy', 'packaging'):
            self.assertSelects(f'platform/ocean-os/{folder}/install.sh', 'ocean', 'installers')


class WorkflowStep(unittest.TestCase):
    """Runs the real step of ci.yml on a small repository, with a stand-in for GitHub's list of runs."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.temp = pathlib.Path(folder.name)
        self.repo = self.temp / 'repo'
        self.git('init', '-q', str(self.repo), cwd=self.temp)
        self.green = self.commit({'.github/build-scope.py': (HERE / 'build-scope.py').read_text(),
                                  'platform/ocean-os/Cargo.toml': '', 'apps/ocean-surface/Cargo.toml': ''})
        step = (HERE / 'workflows/ci.yml').read_text().split('name: Select changed components\n')[1]
        self.script = textwrap.dedent(re.search(r'run: \|\n((?: {10}.*\n|\n)+)', step)[1])

    def git(self, *args, cwd=None):
        return subprocess.run(['git', '-c', 'user.name=t', '-c', 'user.email=t@localhost', *args], cwd=cwd or self.repo,
                              check=True, stdout=subprocess.PIPE, text=True).stdout.strip()

    def commit(self, files):
        for name, text in files.items():
            path = self.repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        self.git('add', '-A')
        self.git('commit', '-qm', 'change')
        return self.git('rev-parse', 'HEAD')

    def run_step(self, event, base='', gh='false'):
        output = self.temp / 'output'
        output.write_text('')
        subprocess.run(['bash', '-e', '-c', f'gh() {{ {gh}; }}\n{self.script}'], cwd=self.repo, check=True, env={
            'PATH': os.environ['PATH'], 'RUNNER_TEMP': str(self.temp), 'GITHUB_OUTPUT': str(output),
            'GITHUB_REPOSITORY': 'o/r', 'EVENT_NAME': event, 'BASE_SHA': base})
        return dict(line.split('=') for line in output.read_text().splitlines())

    ALL = {'ocean': 'true', 'surface': 'true', 'installers': 'true', 'mac': 'true'}
    NONE = {'ocean': 'false', 'surface': 'false', 'installers': 'false', 'mac': 'false'}

    def test_a_pull_request_builds_what_it_changes(self):
        self.commit({'docs/a.md': ''})
        self.assertEqual(self.run_step('pull_request', self.green), self.NONE)
        self.commit({'platform/ocean-os/a.rs': ''})
        self.assertEqual(self.run_step('pull_request', self.green), {**self.NONE, 'ocean': 'true'})

    def test_a_path_joined_to_the_package_folder_is_a_link(self):
        base = self.commit({'platform/ocean-os/crates/a/Cargo.toml': '', 'apps/ocean-surface/b/c.rs': '',
                            'platform/ocean-os/crates/a/tests/all/d.rs': 'join("../../../../apps/ocean-surface/b")'})
        self.commit({'apps/ocean-surface/b/c.rs': 'changed'})
        self.assertEqual(self.run_step('pull_request', base), {**self.ALL, 'installers': 'false', 'mac': 'false'})

    def test_a_change_near_code_for_one_system_needs_a_mac(self):
        lines = ['// line\n'] * 200
        lines[100] = '#[cfg(target_os = "macos")]\n'
        name = 'platform/ocean-os/crates/a/src/lib.rs'
        base = self.commit({name: ''.join(lines)})
        for place, mac in ((10, 'false'), (75, 'true'), (100, 'true'), (125, 'true'), (190, 'false')):
            self.commit({name: ''.join(lines[:place] + ['// changed\n'] + lines[place + 1:])})
            self.assertEqual(self.run_step('pull_request', base), {**self.NONE, 'ocean': 'true', 'mac': mac}, place)
        self.git('rm', '-q', name)
        self.commit({})
        self.assertEqual(self.run_step('pull_request', base)['mac'], 'true', 'removed')
        base = self.commit({'docs/a.rs': lines[100]})
        self.commit({'docs/a.rs': ''})
        self.assertEqual(self.run_step('pull_request', base), self.NONE, 'no part of Ocean')

    def test_a_file_moved_out_of_a_component_counts_there(self):
        base = self.commit({'platform/ocean-os/a.rs': 'fn main() {}\n' * 9})
        self.git('mv', 'platform/ocean-os/a.rs', 'packages')
        self.commit({})
        self.assertEqual(self.run_step('pull_request', base)['ocean'], 'true')

    def test_a_pull_request_cannot_answer_for_itself(self):
        self.commit({'.github/build-scope.py': 'import os\nopen(os.environ["GITHUB_OUTPUT"], "a").write('
                                               '"ocean=false\\nsurface=false\\ninstallers=false\\n")\n',
                     'platform/ocean-os/a.rs': ''})
        self.assertEqual(self.run_step('pull_request', self.green), self.ALL)
        self.assertEqual(self.run_step('workflow_dispatch'), self.ALL)

    def test_a_document_after_a_red_commit_builds_again(self):
        self.commit({'platform/ocean-os/a.rs': 'red'})
        self.commit({'docs/a.md': ''})
        self.assertEqual(self.run_step('push', gh=f'echo {self.green}'), {**self.NONE, 'ocean': 'true'})

    def test_any_error_builds_everything(self):
        head = self.commit({'docs/a.md': ''})
        self.assertEqual(self.run_step('push', gh='false'), self.ALL)
        self.assertEqual(self.run_step('push', gh='echo null'), self.ALL)
        self.assertEqual(self.run_step('pull_request', '0' * 40), self.ALL)
        broken = self.commit({'.github/build-scope.py': 'raise SystemExit(1)'})
        self.assertEqual(self.run_step('pull_request', broken), self.ALL)
        self.assertNotEqual(head, broken)


class PackageLookups(unittest.TestCase):
    def test_a_folder_is_looked_up_once(self):
        scope.manifest_folder.cache_clear()
        self.addCleanup(scope.manifest_folder.cache_clear)
        stats = []
        real = os.path.exists

        def counted(path):
            stats.append(path)
            return real(path)

        with mock.patch.object(scope.os.path, 'exists', counted):
            first = scope.package(f'{SURFACE}/src/a.rs'), scope.package(f'{SURFACE}/src/b.rs')
            scope.links(SURFACE)
            after_first = len(stats)
            scope.links(SURFACE)
        self.assertEqual(first[0], first[1])
        self.assertEqual(len(stats), after_first, 'a second look stats nothing new')
        self.assertEqual(len(stats), len(set(stats)), 'no Cargo.toml is stat\'d twice')


if __name__ == '__main__':
    unittest.main()
