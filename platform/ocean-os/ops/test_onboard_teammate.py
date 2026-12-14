#!/usr/bin/env python3
"""Exercise the real onboarding script with synthetic files and command mocks."""
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest.mock import patch

SOURCE = Path(__file__).parent
MOCK = r'''#!/usr/bin/env python3
import json, os, pathlib, sys
root = pathlib.Path(os.environ["OCEAN_ONBOARD_FIXTURE_HOME"])
name = pathlib.Path(sys.argv[0]).name
with (root / "calls").open("a") as log:
    log.write(json.dumps([name, *sys.argv[1:]]) + "\n")
if name == "uname":
    print("Darwin" if sys.argv[1] == "-s" else "arm64")
elif name == "gh":
    if sys.argv[1:3] == ["auth", "status"]: print("logged in read:packages")
    elif sys.argv[1:3] == ["auth", "token"]:
        print("fake_fixture_token123")
        sys.exit(int(os.environ.get("OCEAN_FIXTURE_TOKEN_EXIT", "0")))
    else: sys.exit(91)
elif name in {"bun", "npm"}:
    if name == "npm" and sys.argv[1:] == ["root", "--global"]:
        print(root / "npm-global/node_modules")
        sys.exit(0)
    if name == "bun" and sys.argv[1:] == ["pm", "bin", "-g"]:
        print(os.environ.get("OCEAN_FIXTURE_BUN_BIN", root / "bin"))
        sys.exit(0)
    sys.exit(int(os.environ.get("OCEAN_FIXTURE_PACKAGE_EXIT", "0")))
elif name == "ocean-update":
    assert not sys.argv[1:]
    assert (pathlib.Path(os.environ.get("OCEAN_CONFIG_DIR", root / ".config/ocean-rs"))
            / "member.toml").is_file()
elif name in {"ocean", "ocean-daemon"}:
    sys.exit(92) # Verify provenance without running the TUI or daemon.
else:
    sys.exit(93) # Any service/network/login operation is a fixture failure.
'''


class Onboarding(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="ocean-onboard-fixture-")
        self.root = Path(self.tmp.name).resolve()
        self.ops = self.root / "repo/ops"
        self.ops.mkdir(parents=True)
        text = (SOURCE / "onboard-teammate.sh").read_text()
        # Same policy as existing installer fixtures: leave process HOME intact.
        (self.ops / "onboard-teammate.sh").write_text(text.replace("$HOME", "$OCEAN_ONBOARD_FIXTURE_HOME"))
        shutil.copyfile(SOURCE / "onboarding_files.py", self.ops / "onboarding_files.py")
        self.bin = self.root / "bin"
        self.bin.mkdir()
        (self.bin / "python3").symlink_to(sys.executable)
        for name in ["uname", "gh", "bun", "ocean", "ocean-daemon", "ocean-update", "launchctl", "curl", "security"]:
            path = self.bin / name
            path.write_text(MOCK)
            path.chmod(0o755)
        self.package = self.root / "npm-global/node_modules/@kingmaker-systems/ocean"
        self.package.mkdir(parents=True)
        bins = {"ocean": "bin/ocean", "ocean-daemon": "bin/ocean-daemon", "ocean-update": "ocean-update.sh"}
        (self.package / "package.json").write_text(json.dumps({"name": "@kingmaker-systems/ocean", "bin": bins}))
        for name, target in bins.items():
            source = self.bin / name
            dest = self.package / target
            dest.parent.mkdir(exist_ok=True)
            source.rename(dest)
            source.symlink_to(dest)
        self.env = os.environ.copy()
        self.env.update(OCEAN_ONBOARD_FIXTURE_HOME=str(self.root), PATH=f"{self.bin}:/usr/bin:/bin")
        for key in ["OCEAN_CONFIG_DIR", "XDG_CONFIG_HOME", "OCEAN_FIXTURE_PACKAGE_EXIT", "OCEAN_FIXTURE_TOKEN_EXIT", "OCEAN_FIXTURE_BUN_BIN"]:
            self.env.pop(key, None)
        self.member = self.root / ".config/ocean-rs/member.toml"
        self.npmrc = self.root / ".npmrc"

    def tearDown(self):
        self.tmp.cleanup()

    def run_script(self, *extra, success=True):
        before = len(self.calls())
        result = subprocess.run(["/bin/bash", str(self.ops / "onboard-teammate.sh"), "--model", "openai/gpt-6.1-sol", "--member", "fixture.member", *extra], env=self.env, text=True, capture_output=True)
        self.assertEqual(result.returncode == 0, success, result.stdout + result.stderr)
        self.assertNotIn("fake_fixture_token123", result.stdout + result.stderr)
        self.assertEqual(self.env.get("HOME"), os.environ.get("HOME"))
        calls = self.calls()[before:]
        self.assertFalse(any(c[0] in {"launchctl", "curl", "security", "ocean", "ocean-daemon"} for c in calls), calls)
        updates = [["ocean-update"]] if success and "--dry-run" not in extra else []
        self.assertEqual([c for c in calls if c[0] == "ocean-update"], updates)
        if updates:
            self.assertEqual(calls[-1], ["ocean-update"])
        return result

    def calls(self):
        return [json.loads(line) for line in (self.root / "calls").read_text().splitlines()] if (self.root / "calls").exists() else []

    def test_real_script_escapes_identity_and_keeps_private_modes(self):
        name = 'A "quoted" \\ name Ω'
        self.npmrc.write_text("save-exact=true\n")
        self.run_script("--display-name", name)
        self.assertEqual(tomllib.loads(self.member.read_text()), {"member_id": "fixture.member", "display_name": name})
        self.assertEqual(stat.S_IMODE(self.member.stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(self.member.parent.stat().st_mode), 0o700)
        self.assertEqual(stat.S_IMODE(self.npmrc.stat().st_mode), 0o600)
        self.assertIn("save-exact=true", self.npmrc.read_text())
        self.assertEqual([c for c in self.calls() if c[0] == "bun"], [["bun", "add", "-g", "@kingmaker-systems/ocean@latest"], ["bun", "pm", "bin", "-g"]])

    def test_rerun_preserves_unrelated_npm_lines_without_duplicates(self):
        self.npmrc.write_text("other=keep\n@risingtides-dev:registry=https://npm.pkg.github.com\n@kingmaker-systems:registry=https://old.invalid\n//npm.pkg.github.com/:_authToken=old_fixture\n")
        self.run_script()
        before = self.npmrc.read_text(), self.member.read_text()
        self.run_script()
        self.assertEqual(before, (self.npmrc.read_text(), self.member.read_text()))
        self.assertEqual(self.npmrc.read_text().count("_authToken="), 1)
        self.assertIn("other=keep", self.npmrc.read_text())
        self.assertIn("@risingtides-dev:registry=https://npm.pkg.github.com", self.npmrc.read_text())
        self.assertEqual(self.npmrc.read_text().count("@kingmaker-systems:registry="), 1)
        self.assertIn("@kingmaker-systems:registry=https://npm.pkg.github.com", self.npmrc.read_text())

    def test_dry_run_has_no_auth_network_or_mutations(self):
        self.run_script("--dry-run")
        self.assertFalse(self.npmrc.exists())
        self.assertFalse(self.member.parent.exists())
        self.assertTrue(all(c[0] == "uname" for c in self.calls()))

    def test_npm_personal_package_blocks_before_credentials_or_mutations(self):
        (self.bin / "bun").unlink()
        npm = self.bin / "npm"
        npm.write_text(MOCK)
        npm.chmod(0o755)
        (self.root / "npm-global/node_modules/@risingtides-dev/ocean").mkdir(parents=True)
        result = self.run_script(success=False)
        self.assertIn("npm pack @kingmaker-systems/ocean@latest", result.stderr)
        self.assertIn("npm uninstall -g @risingtides-dev/ocean", result.stderr)
        self.assertFalse(self.npmrc.exists())
        self.assertFalse(self.member.exists())
        self.assertFalse(any(c[0] == "gh" for c in self.calls()))
        self.assertEqual([c for c in self.calls() if c[0] == "npm"], [["npm", "root", "--global"]])

    def test_npm_org_install_after_personal_package_removal(self):
        (self.bin / "bun").unlink()
        npm = self.bin / "npm"
        npm.write_text(MOCK)
        npm.chmod(0o755)
        self.run_script()
        self.assertEqual([c for c in self.calls() if c[0] == "npm"], [
            ["npm", "root", "--global"],
            ["npm", "install", "-g", "@kingmaker-systems/ocean@latest"],
        ])

    def test_personal_npm_package_also_blocks_when_bun_is_available(self):
        npm = self.bin / "npm"
        npm.write_text(MOCK)
        npm.chmod(0o755)
        (self.root / "npm-global/node_modules/@risingtides-dev/ocean").mkdir(parents=True)
        self.run_script(success=False)
        self.assertFalse(self.npmrc.exists())
        self.assertFalse(self.member.exists())
        self.assertFalse(any(c[0] in {"bun", "gh"} for c in self.calls()))
        self.assertEqual([c for c in self.calls() if c[0] == "npm"], [["npm", "root", "--global"]])

    def test_personal_command_from_inactive_npm_prefix_blocks_before_auth(self):
        npm = self.bin / "npm"
        npm.write_text(MOCK)
        npm.chmod(0o755)
        manifest = self.package / "package.json"
        data = json.loads(manifest.read_text())
        data["name"] = "@risingtides-dev/ocean"
        manifest.write_text(json.dumps(data))
        self.run_script(success=False)
        self.assertFalse(self.npmrc.exists())
        self.assertFalse(self.member.exists())
        self.assertFalse(any(c[0] in {"bun", "gh"} for c in self.calls()))

    def test_nonpackage_command_shadowing_install_does_not_write_identity(self):
        command = self.bin / "ocean"
        command.unlink()
        command.write_text(MOCK)
        command.chmod(0o755)
        self.run_script(success=False)
        self.assertFalse(self.member.exists())

    def test_mixed_org_installations_do_not_write_identity(self):
        other = self.root / "another-org-install"
        shutil.copytree(self.package, other)
        command = self.bin / "ocean-update"
        command.unlink()
        command.symlink_to(other / "ocean-update.sh")
        self.run_script(success=False)
        self.assertFalse(self.member.exists())

    def test_older_org_install_shadowing_updated_bun_does_not_write_identity(self):
        other = self.root / "updated-bun-package"
        shutil.copytree(self.package, other)
        updated_bin = self.root / "updated-bun-bin"
        updated_bin.mkdir()
        for name, target in json.loads((other / "package.json").read_text())["bin"].items():
            (updated_bin / name).symlink_to(other / target)
        self.env["OCEAN_FIXTURE_BUN_BIN"] = str(updated_bin)
        self.run_script(success=False)
        self.assertFalse(self.member.exists())
        self.env["PATH"] = f"{updated_bin}:{self.env['PATH']}"
        self.run_script()
        self.assertTrue(self.member.exists())

    def test_older_org_install_shadowing_updated_npm_does_not_write_identity(self):
        (self.bin / "bun").unlink()
        npm = self.bin / "npm"
        npm.write_text(MOCK)
        npm.chmod(0o755)
        other = self.root / "old-npm-package"
        shutil.copytree(self.package, other)
        for name, target in json.loads((other / "package.json").read_text())["bin"].items():
            command = self.bin / name
            command.unlink()
            command.symlink_to(other / target)
        self.run_script(success=False)
        self.assertFalse(self.member.exists())

    def test_wrong_package_bin_target_does_not_write_identity(self):
        manifest = self.package / "package.json"
        data = json.loads(manifest.read_text())
        data["bin"]["ocean"] = "bin/ocean-daemon"
        manifest.write_text(json.dumps(data))
        self.run_script(success=False)
        self.assertFalse(self.member.exists())

    def test_malformed_identity_fails_before_package_or_auth(self):
        self.member.parent.mkdir(parents=True)
        for text in ['member_id = "fixture.member"\nunknown = "x"\n', 'member_id = "fixture.member"\nmember_id = "other"\n', 'member_id = "fixture.member"\ndisplay_name = "broken\\q"\n']:
            self.member.write_text(text)
            self.run_script(success=False)
            self.assertEqual(self.member.read_text(), text)
        self.assertTrue(all(c[0] == "uname" for c in self.calls()))
        self.run_script("--force")
        self.assertEqual(tomllib.loads(self.member.read_text())["member_id"], "fixture.member")

    def test_other_identity_requires_force(self):
        self.member.parent.mkdir(parents=True)
        self.member.write_text('member_id = "other"\n')
        self.run_script(success=False)
        self.run_script("--force")
        self.assertEqual(tomllib.loads(self.member.read_text())["member_id"], "fixture.member")

    def test_invalid_inputs_fail_without_credentials(self):
        for extra in [("--display-name", "control\rname"), ("--display-name", "x" * 81), ("--member", "with space"), ("--model",)]:
            self.run_script(*extra, success=False)
        self.assertFalse(any(c[0] == "gh" for c in self.calls()))

    def test_symlink_file_and_parent_targets_are_not_touched(self):
        victim = self.root / "victim"
        victim.write_text("preserved")
        victim.chmod(0o644)
        self.npmrc.symlink_to(victim)
        self.run_script("--force", success=False)
        self.assertEqual(victim.read_text(), "preserved")
        self.assertEqual(stat.S_IMODE(victim.stat().st_mode), 0o644)
        self.npmrc.unlink()
        self.member.parent.mkdir(parents=True)
        self.member.symlink_to(victim)
        self.run_script("--force", success=False)
        self.member.unlink()
        self.member.parent.rmdir()
        self.member.parent.symlink_to(self.root)
        self.run_script("--force", success=False)
        self.assertFalse(any(c[0] == "gh" for c in self.calls()))

    def test_package_failure_does_not_write_identity(self):
        self.env["OCEAN_FIXTURE_PACKAGE_EXIT"] = "17"
        self.run_script(success=False)
        self.assertFalse(self.member.exists())

    def test_failed_token_producer_cannot_replace_npmrc(self):
        self.npmrc.write_text("existing=preserved\n")
        self.npmrc.chmod(0o640)
        self.env["OCEAN_FIXTURE_TOKEN_EXIT"] = "17"
        self.run_script(success=False)
        self.assertEqual(self.npmrc.read_text(), "existing=preserved\n")
        self.assertEqual(stat.S_IMODE(self.npmrc.stat().st_mode), 0o640)
        self.assertFalse(self.member.exists())
        self.assertFalse(any(c[0] in {"bun", "npm"} for c in self.calls()))

    def test_hardlinked_destination_is_refused(self):
        victim = self.root / "hardlink-victim"
        victim.write_text("preserved")
        self.npmrc.hardlink_to(victim)
        self.run_script("--force", success=False)
        self.assertEqual(victim.read_text(), "preserved")
        self.assertFalse(any(c[0] == "gh" for c in self.calls()))

    def test_parent_swap_cannot_redirect_identity_or_token_writes(self):
        spec = importlib.util.spec_from_file_location("onboarding_files_fixture", SOURCE / "onboarding_files.py")
        files = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(files)
        for action, name in [("identity", "member.toml"), ("npmrc", ".npmrc")]:
            with self.subTest(action=action):
                parent = self.root / action
                parent.mkdir()
                outside = self.root / (action + "-outside")
                outside.mkdir(mode=0o755)
                outside.chmod(0o755)
                sentinel = outside / name
                sentinel.write_text("outside sentinel")
                sentinel.chmod(0o644)
                held = self.root / (action + "-held")
                original_open = os.open
                swapped = False

                def swap_at_creation(path, flags, *args, **kwargs):
                    nonlocal swapped
                    if flags & os.O_CREAT and Path(path).name.startswith("." + name + "."):
                        self.assertFalse(swapped)
                        parent.rename(held)
                        parent.symlink_to(outside, target_is_directory=True)
                        swapped = True
                    return original_open(path, flags, *args, **kwargs)

                argv = ["onboarding_files.py", action]
                if action == "identity":
                    argv += ["--config-dir", str(parent), "--member", "fixture.member"]
                else:
                    argv += ["--npmrc", str(parent / name)]
                with patch.object(files.os, "open", side_effect=swap_at_creation), patch.object(sys, "argv", argv), patch.object(sys, "stdin", io.StringIO("fake_fixture_token123")):
                    files.main()
                self.assertTrue(swapped)
                self.assertEqual(sentinel.read_text(), "outside sentinel")
                self.assertEqual(stat.S_IMODE(sentinel.stat().st_mode), 0o644)
                self.assertEqual(stat.S_IMODE(outside.stat().st_mode), 0o755)
                self.assertTrue((held / name).is_file())
                self.assertEqual(stat.S_IMODE((held / name).stat().st_mode), 0o600)
                self.assertEqual(list(outside.iterdir()), [sentinel])

    def test_missing_real_package_binary_refuses_completion(self):
        (self.bin / "ocean-update").unlink()
        self.run_script(success=False)
        self.assertFalse(self.member.exists())

    def test_config_override_is_used_without_service_configuration(self):
        self.env["OCEAN_CONFIG_DIR"] = str(self.root / "configured")
        self.run_script()
        self.assertFalse(self.member.exists())
        self.assertEqual(tomllib.loads((self.root / "configured/member.toml").read_text())["member_id"], "fixture.member")
        self.assertFalse((self.root / "Library").exists())


if __name__ == "__main__":
    unittest.main()
