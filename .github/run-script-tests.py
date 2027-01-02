#!/usr/bin/env python3
"""Run the script tests of one or more groups; fail when Git holds an unlisted one.

    python3 .github/run-script-tests.py rules installers
"""
import concurrent.futures
import fnmatch
import os
import pathlib
import posixpath
import re
import subprocess
import sys
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
TEST = re.compile(r'(?:test[-_].+|.+[-_.]test)\.(?:py|sh|mjs|cjs|js|ts)')

# Group -> one test a line: its folder, then the command that runs it there.
GROUPS = {
    'rules': '''
        .                                               python3 -B .github/test-build-scope.py
        .                                               python3 -B .github/test-ci-contract.py
        .                                               python3 -B .github/test-release-workflow.py
        .                                               python3 -B .github/test-run-script-tests.py
        .                                               python3 -B -m unittest tools/oceanmesh/test_oceanmesh.py
        apps/ocean-surface                              node scripts/native-events.test.mjs
        apps/ocean-surface                              node scripts/observatory-connection.test.mjs
        apps/ocean-surface                              node scripts/observatory-forced-colors.test.mjs
        apps/ocean-surface                              node scripts/social-cards.test.mjs
        apps/ocean-surface                              node scripts/surface-auto-deploy.test.mjs
        apps/ocean-surface                              node scripts/surface-scripts.test.mjs
        apps/ocean-surface                              node scripts/sw-alerts.test.mjs
        apps/ocean-surface                              node scripts/sw-connect.test.mjs
        apps/ocean-surface                              node scripts/sw-wasm-magic.test.mjs
        apps/ocean-surface/packaging                    python3 -B -m unittest test_desktop.py
        apps/ocean-surface/packaging                    python3 -B -m unittest test_sign_macos.py
        packages/ocean-agents/assistants/bonzai/harness python3 -B -m unittest test_bonzai.py
        packages/ocean-agents/couriers/tests            python3 -B -m unittest test_router.py
        packages/ocean-agents/couriers/tests            python3 -B -m unittest test_slack.py
        platform/ocean-os/crates/ocean-daemon           node src/devices/connect.test.mjs
        platform/ocean-os/integrations/coding-engines   python3 -B -m unittest test_worker.py
        platform/ocean-os/integrations/coding-hosts     python3 -B -m unittest test_connect.py
        platform/ocean-os/integrations/grokbot          python3 -B -m unittest test_control.py
        platform/ocean-os/integrations/grokbot          python3 -B -m unittest test_native_handoff.py
        platform/ocean-os/integrations/grokbot          python3 -B -m unittest test_setup.py
        platform/ocean-os/integrations/grokbot          python3 -B -m unittest test_transport.py
        platform/ocean-os/integrations/herdr            python3 -B -m unittest test_start.py
        platform/ocean-os/ops                           python3 -B -m unittest test_archive_subagent_runs.py
        platform/ocean-os/ops                           python3 -B -m unittest test_auto_release.py
        platform/ocean-os/ops                           python3 -B -m unittest test_browser_pool_image.py
        platform/ocean-os/ops                           python3 -B -m unittest test_new_tools.py
        platform/ocean-os/ops                           python3 -B -m unittest test_ocean_eval.py
        platform/ocean-os/ops                           python3 -B -m unittest test_ocean_week.py
        platform/ocean-os/ops                           python3 -B -m unittest test_rule_count.py
        platform/ocean-os/ops                           python3 -B -m unittest test_score.py
        platform/ocean-os/ops                           python3 -B -m unittest test_stand_in.py
        platform/ocean-os/ops/browser-pool              python3 -B -m unittest test_desktop_actions.py
        platform/ocean-os/ops/browser-pool              python3 -B -m unittest test_gateway.py
        platform/ocean-os/ops/browser-pool              python3 -B -m unittest test_pool_service.py
        platform/ocean-os/ops/phone-pool                python3 -B -m unittest test_phone_actions.py
        platform/ocean-os/ops/phone-pool                python3 -B -m unittest test_phone_runner.py
        platform/ocean-os/ops/phone-pool                python3 -B -m unittest test_phone_runtime.py
        platform/ocean-os/ops/phone-pool                python3 -B -m unittest test_phone_service.py
        platform/ocean-os/packaging                     python3 -B -m unittest test_build_web_bundle.py
        platform/ocean-os/packaging                     python3 -B -m unittest test_license_inventory.py
        platform/ocean-os/xtask                         python3 -B -m unittest test_phase3_capacity.py
    ''',
    # Minutes long, so ci.yml leaves them to main when a pull request touches no installer.
    'installers': '''
        platform/ocean-os/ops                           python3 -B -m unittest test_install_browser_pool.py
        platform/ocean-os/ops                           python3 -B -m unittest test_install_ocean_daemon.py
        platform/ocean-os/ops                           python3 -B -m unittest test_install_whisper_server.py
        platform/ocean-os/ops                           python3 -B -m unittest test_ocean_update.py
        platform/ocean-os/ops                           python3 -B -m unittest test_onboard_teammate.py
        platform/ocean-os/ops                           python3 -B -m unittest test_update_ocean_daemon.py
    ''',
    # On the debug build of the job `daemon`.
    'daemon': '''
        platform/ocean-os                               python3 -B ../../.github/test-daemon-startup.py target/debug/ocean-daemon "$GITHUB_SHA" --mcp target/debug/ocean-mcp
        platform/ocean-os                               python3 -B ../../.github/test-room-package.py target/debug/ocean-daemon "$GITHUB_SHA"
        platform/ocean-os/ops                           OCEAN_EVAL_TEST_DAEMON="$PWD/../target/debug/ocean-daemon" python3 -B -m unittest test_ocean_eval.py test_ocean_week.py test_score.py -k real_daemon
    ''',
    # After the job `surface-linux` built both extensions.
    'extensions': '''
        apps/ocean-surface                              node scripts/extension-inventory.test.mjs
        apps/ocean-surface/vscode-extension             node --test tests/*.test.cjs
    ''',
}
ELSEWHERE = {
    '.github/test-windows-installer.py': 'release.yml runs it on Windows',
    'platform/ocean-os/packaging/npm/test-package.sh': 'release.yml runs it on the staged package',
    'apps/ocean-surface/scripts/test-tauri-rooms.sh': 'drives the desktop app on a Mac with a screen',
}


def rows(group):
    return [line.split(None, 1) for line in GROUPS[group].strip().splitlines()]


def problems(files):
    """Test files that no group names, and names without a file."""
    named = set(ELSEWHERE)
    for folder, command in (row for group in GROUPS for row in rows(group)):
        named |= {posixpath.normpath(posixpath.join(folder, word)) for word in command.split()
                  if TEST.fullmatch(posixpath.basename(word))}
    tests = [file for file in files if TEST.fullmatch(posixpath.basename(file))]
    return ([f'{test}: not listed in .github/run-script-tests.py' for test in tests
             if not any(fnmatch.fnmatchcase(test, name) for name in named)]
            + [f'{name}: listed in .github/run-script-tests.py, but not in Git' for name in sorted(named)
               if not fnmatch.filter(tests, name)])


def run(row):
    folder, command = row
    start = time.monotonic()
    result = subprocess.run(command, shell=True, cwd=ROOT / folder, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, text=True, errors='replace')
    passed = result.returncode == 0
    print(f'{"passed" if passed else "FAILED"} in {time.monotonic() - start:.0f} s: {folder}: {command}\n'
          + ('' if passed else result.stdout), flush=True)
    return passed


def main(groups):
    files = subprocess.run(['git', 'ls-files', '-z'], cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True).stdout
    wrong = problems(files.split('\0'))
    for problem in wrong:
        print(problem)
    with concurrent.futures.ThreadPoolExecutor(os.cpu_count()) as pool:
        passed = list(pool.map(run, [row for group in groups for row in rows(group)]))
    print(f'{sum(passed)} of {len(passed)} script tests passed')
    return 0 if all(passed) and not wrong else 1


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
