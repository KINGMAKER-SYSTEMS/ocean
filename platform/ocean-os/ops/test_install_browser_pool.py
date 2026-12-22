#!/usr/bin/env python3
"""Offline fixtures: redirect copied HOME tokens, never the process HOME.

Colima, docker, tailscale, openssl, launchd, lsof and curl are mocked; no VM,
image, token or LaunchAgent is ever created for real. Filesystem operations run
in a private temporary tree; plutil lint uses the real tool when available.
"""
import ast
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest

SOURCE = Path(__file__).with_name("install-browser-pool.sh")
EGRESS = Path(__file__).parent / "browser-pool" / "ocean-pool-egress"
EGRESS_BIN = "/usr/local/sbin/ocean-pool-egress"
MARK = "# ocean-browser-pool managed provision sha256="
# What colima 0.10.3 writes for a new profile around the provision key.
COLIMA_YAML = """# Number of CPUs to be allocated to the virtual machine.
cpu: 12

# Custom provision scripts for the virtual machine.
# Provisioning scripts are executed on startup and therefore needs to be idempotent.
# Default: []
provision: null

# Modify ~/.ssh/config automatically to include a SSH config for the virtual machine.
sshConfig: true
"""
LABEL = "dev.risingtides.ocean-browser-pool"
TOKEN = "f" * 16 + "0123456789abcdef" * 3
TAILNET = "100.64.0.7"
VM_START = ["start", "--profile", "ocean-browsers", "--runtime", "docker", "--cpu", "12",
            "--memory", "48", "--disk", "40", "--root-disk", "20", "--mount", "none",
            "--activate=false"]
# Lines from `colima start --help` (0.10.3) the installer relies on.
COLIMA_HELP = """  -d, --disk int                    disk size in GiB (default 100)
  -V, --mount strings               directories to mount, suffix ':w' for writable, disable with 'none'
      --root-disk int               disk size in GiB for the root filesystem (default 20)"""
GIB_KIB = 1024 * 1024

MOCK = r'''
import json, os, pathlib, plistlib, subprocess, sys
root = pathlib.Path(os.environ["POOL_FIXTURE_ROOT"])
path = root / "state.json"
state = json.loads(path.read_text())
name = pathlib.Path(sys.argv[0]).name
args = sys.argv[1:]
state["calls"].append([name] + args)
def end(code=0, text=None):
    path.write_text(json.dumps(state))
    if text is not None:
        print(text)
    sys.exit(code)
def flag(key):
    return args[args.index(key) + 1]
if name == "uname":
    end(text=state.get("platform", "Darwin"))
if name == "brew":
    end(98)
if name == "pgrep":
    starting = state.get("vm_starting", 0)  # how many more checks find the service's own colima start
    state["vm_starting"] = max(0, starting - 1)
    end(state.get("pgrep_status", 0 if starting else 1))
if name == "openssl":
    assert args == ["rand", "-hex", "32"], args
    end(text=state.get("generated_token", "ab" * 32))
if name == "tailscale":
    assert args == ["ip", "-4"], args
    end(state.get("tailscale_status", 0), state.get("tailscale_ip", "100.64.0.7\nfd7a::1"))
if name == "df":
    assert args[0] == "-Pk" and len(args) == 2, args
    state["df_path"] = args[1]
    end(0, "Filesystem 1024-blocks Used Available Capacity Mounted on\n"
        f"/dev/fixture 999999999 1 {state.get('free_kib', 500 << 20)} 1% /")
if name == "du":
    assert args[0] == "-sk" and len(args) == 2, args
    relative = os.path.relpath(args[1], os.environ["COLIMA_HOME"])
    end(0, f"{state.get('allocated_kib', {}).get(relative, 0)}\t{args[1]}")
if name == "colima":
    vm = state.get("vm")
    if args == ["start", "--help"]:
        end(0, state.get("help", os.environ["POOL_COLIMA_HELP"]))
    if not os.path.isdir(os.environ["COLIMA_HOME"]):
        # Colima 0.10.3 ignores a COLIMA_HOME that does not exist and silently
        # uses ~/.colima, where the operator's other VMs live.
        end(97, "COLIMA_HOME is missing: this would act in ~/.colima")
    if args[0] == "status":
        end(0 if vm and vm["status"] == "Running" else 1)
    if args == ["list", "--json"]:
        lines = [json.dumps({"name": "default", "status": "Running", "cpus": 12,
                             "memory": 48 << 30, "runtime": "docker"})]
        if vm:
            lines.append(json.dumps(dict(vm, name="ocean-browsers")))
        end(0, "\n".join(lines))
    if args[0] == "start":
        if state.get("start_failure"):
            end(1)
        state["vm"] = {"status": "Running", "cpus": int(flag("--cpu")),
                       "memory": int(flag("--memory")) << 30, "runtime": flag("--runtime")}
        # Colima 0.10 layout: root disk + rendered lima.yaml, and a separate data disk.
        lima = pathlib.Path(os.environ["COLIMA_HOME"]) / "_lima"
        (lima / "colima-ocean-browsers").mkdir(parents=True, exist_ok=True)
        (lima / "_disks/colima-ocean-browsers").mkdir(parents=True, exist_ok=True)
        (lima / "_disks/colima-ocean-browsers/datadisk").touch()
        mounts = (state.get("start_mounts") or
                  ('mounts: []' if flag("--mount") == "none" else 'mounts:\n    - location: "~"\n      writable: true'))
        config = pathlib.Path(os.environ["COLIMA_HOME"]) / "ocean-browsers/colima.yaml"
        template = os.environ["POOL_COLIMA_YAML"]
        if config.exists():
            # --save-config re-encodes the file onto Colima's template: comments the
            # template lacks are dropped, and lists and block scalars are re-indented
            # and re-styled (go-yaml writes `|-` and 4-space sequences).
            known = set(template.splitlines())
            out, inside = [], False
            for line in config.read_text().splitlines():
                if line.startswith("#") and line not in known:
                    continue
                if line and not line[0].isspace():
                    inside = line.startswith("provision:")
                elif inside and line:
                    line = "  " + (line + "-" if line.endswith("script: |") else line)
                out.append(line)
            config.write_text("\n".join(out) + "\n")
            state["colima_rewrites"] = state.get("colima_rewrites", 0) + 1
        elif not state.get("no_colima_yaml"):
            config.parent.mkdir(parents=True, exist_ok=True)
            config.write_text(state.get("colima_yaml", template))
        (lima / "colima-ocean-browsers/lima.yaml").write_text(
            f"vmType: vz\n{mounts}\nmountType: virtiofs\nprovision:\n    - mode: system\n")
        end()
    if args[:4] == ["ssh", "--profile", "ocean-browsers", "--"]:
        command = args[4:]
        if command == ["sh", "-s"]:
            state.setdefault("provision_runs", []).append(sys.stdin.read())
            if state.get("egress_apply_failure"):
                end(1)
            state["egress_applied"] = True
            end()
        if command == ["hostname"]:
            # A guest on a shared Colima network can answer for another VM.
            end(0, state.get("guest_hostname", "colima-ocean-browsers"))
        if command == ["sudo", "/usr/local/sbin/ocean-pool-egress", "check"]:
            end(0 if state.get("egress_applied") and not state.get("egress_check_failure") else 1)
        end(98)
    if args[0] == "stop":
        if vm:
            vm["status"] = "Stopped"
        end()
    if args[0] == "delete":
        state["vm"] = None
        end()
    end(98)
if name == "limactl":
    assert args == ["stop", "--force", "colima-ocean-browsers"], args
    assert os.environ["LIMA_HOME"] == os.path.join(os.environ["COLIMA_HOME"], "_lima")
    if state.get("vm"):
        state["vm"]["status"] = "Stopped"
    end()
if name == "docker":
    if args[:3] == ["--context", "colima-ocean-browsers", "build"]:
        end(1 if state.get("build_failure") else 0)
    if args == ["--context", "colima-ocean-browsers", "info", "--format", "{{.Name}}"]:
        end(0, state.get("engine_name", "colima-ocean-browsers"))
    end(98)
if name == "launchctl":
    action = args[0]
    if action == "print":
        if state.get("pending", 0):
            state["pending"] -= 1
            if state["pending"] == 0:
                state["loaded"] = False
                state.pop("job_pid", None)
        if state.get("loaded"):
            end(0, f"{args[1]} = {{\n\tstate = running\n\tpid = {state['job_pid']}\n}}")
        end(113)
    if action == "bootout":
        state["pending"] = state.get("unload_polls", 2)
        end()
    if action == "bootstrap":
        if state.get("loaded"):
            end(98)
        plist = plistlib.loads(pathlib.Path(args[-1]).read_bytes())
        argv = plist["ProgramArguments"]
        state["bootstraps"] = state.get("bootstraps", 0) + 1
        state["loaded"] = True
        state["active_host"] = argv[argv.index("--host") + 1]
        state["active_port"] = argv[argv.index("--port") + 1]
        state["active_gateway_host"] = argv[argv.index("--gateway-host") + 1]
        state["active_gateway_port"] = argv[argv.index("--gateway-port") + 1]
        state["service_token"] = plist["EnvironmentVariables"]["OCEAN_BROWSER_POOL_TOKEN"]
        state["next_pid"] = state.get("next_pid", 5100) + 1
        state["job_pid"] = state["next_pid"]
        end()
    end(98)
if name == "lsof":
    port = args[1].split(":", 1)[1]
    entries = []
    if state.get("loaded") and state.get("active_port") == port:
        entries.append((state["job_pid"], state["active_host"]))
    if (state.get("loaded") and state.get("active_gateway_port") == port
            and not state.get("gateway_unbound")):
        entries.append((state["job_pid"], state["active_gateway_host"]))
    if port in state.get("foreign_ports", []):
        entries.append((999, "0.0.0.0"))
    if not entries:
        end(1)
    end(0, "\n".join(f"p{pid}\nf3\nn{'*' if host == '0.0.0.0' else host}:{port}"
                     for pid, host in entries))
if name == "curl":
    config = sys.stdin.read()
    state["health_url"] = args[-1]
    state["health_config"] = config
    expected = f'header = "Authorization: Bearer {state.get("service_token")}"\n'
    end(0, str(state.get("health_status", 200) if config == expected else 401))
if name == "sleep":
    end()
if name == "plutil":
    try:
        plistlib.loads(pathlib.Path(args[-1]).read_bytes())
    except Exception:
        end(1)
    real = os.environ.get("POOL_REAL_PLUTIL")
    if real:
        end(subprocess.run([real] + args, stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL).returncode)
    end()
end(98)
'''


class BrowserPoolInstaller(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="browser-pool-install-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.home = self.root / "home & | \\ <fixture>"
        self.home.mkdir()
        self.repo = self.root / "repo"
        (self.repo / "ops/browser-pool").mkdir(parents=True)
        (self.repo / "deploy").mkdir()
        (self.repo / "ops/browser-pool/pool_service.py").write_text("# fixture service v1\n")
        (self.repo / "ops/browser-pool/gateway.py").write_text("# fixture gateway v1\n")
        (self.repo / "ops/browser-pool/desktop_actions.py").write_text("# fixture desktop v1\n")
        shutil.copyfile(EGRESS, self.repo / "ops/browser-pool/ocean-pool-egress")
        self.script = self.repo / "ops" / SOURCE.name
        self.script.write_text(SOURCE.read_text().replace(
            "$HOME", "$OCEAN_POOL_FIXTURE_HOME").replace(
            'LAUNCH_PATH="/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"',
            f'LAUNCH_PATH="{self.root}/homebrew/bin"').replace(
            "/Applications/Tailscale.app", str(self.root / "Tailscale.app")).replace(
            "/opt/homebrew/bin", str(self.root / "homebrew/bin")).replace(
            "/usr/local/bin", str(self.root / "local/bin")))
        shutil.copyfile(SOURCE.parent.parent / "deploy" / f"{LABEL}.plist",
                        self.repo / "deploy" / f"{LABEL}.plist")
        self.bin = self.root / "bin"
        self.bin.mkdir()
        mock = self.bin / "mock"
        mock.write_text(f"#!{sys.executable}\n" + MOCK)
        mock.chmod(0o755)
        for name in ("uname", "brew", "openssl", "tailscale", "colima", "docker",
                     "launchctl", "lsof", "curl", "sleep", "plutil", "df", "du", "pgrep", "limactl"):
            (self.bin / name).symlink_to(mock)
        launch_docker = self.root / "homebrew/bin/docker"
        launch_docker.parent.mkdir(parents=True)
        for tool in ("docker", "colima", "limactl"):
            launch_docker.with_name(tool).symlink_to(mock)
        self.env = {k: v for k, v in os.environ.items() if k != "COLIMA_HOME"}
        self.env.update(PATH=f"{self.bin}:/usr/bin:/bin:/usr/sbin:/sbin",
                        POOL_FIXTURE_ROOT=str(self.root),
                        OCEAN_POOL_FIXTURE_HOME=str(self.home),
                        POOL_COLIMA_HELP=COLIMA_HELP,
                        POOL_COLIMA_YAML=COLIMA_YAML,
                        OCEAN_BROWSER_POOL_HEALTH_ATTEMPTS="3")
        real_plutil = shutil.which("plutil")
        if real_plutil:
            self.env["POOL_REAL_PLUTIL"] = real_plutil
        self.state_file = self.root / "state.json"
        self.state_file.write_text(json.dumps({"calls": [], "loaded": False, "vm": None}))
        self.plist = self.home / f"Library/LaunchAgents/{LABEL}.plist"
        self.pool = self.home / ".local/share/ocean/browser-pool"
        self.service = self.pool / "pool_service.py"
        self.gateway = self.pool / "gateway.py"
        self.desktop = self.pool / "desktop_actions.py"
        self.token_file = self.home / ".config/ocean-rs/browser-pool.env"
        # The installer's default COLIMA_HOME: one of its own, next to the pool files.
        self.colima = self.home / ".local/share/ocean/colima"

    def configure(self, **values):
        state = self.state()
        state.update(values)
        self.state_file.write_text(json.dumps(state))

    def state(self):
        return json.loads(self.state_file.read_text())

    def run_script(self, *args, ok=True, env=None):
        result = subprocess.run(["bash", str(self.script), *args], env=env or self.env,
                                capture_output=True, text=True)
        if ok:
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        else:
            self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        return result

    def calls(self, name, action=None):
        return [c[1:] for c in self.state()["calls"]
                if c[0] == name and (action is None or c[1] == action)
                and c[1:] != ["start", "--help"]]  # the flag probe is asserted separately

    def rendered(self):
        return plistlib.loads(self.plist.read_bytes())

    def file_token(self):
        return self.token_file.read_text().removeprefix("OCEAN_BROWSER_POOL_TOKEN=").strip()

    def assert_no_staging(self):
        self.assertEqual(list(self.home.rglob(".ocean-browser-pool.*")), [])
        self.assertEqual(list(self.home.rglob(".pool_service.*")), [])
        self.assertEqual(list(self.home.rglob(".browser-pool.env.*")), [])
        self.assertFalse((self.home / ".local/share/ocean/.browser-pool-install-lock").exists())

    def test_help_and_argument_errors_have_no_side_effects(self):
        self.assertIn("Usage:", self.run_script("--help").stdout)
        cases = [("--unknown",), ("--bind",), ("--port",), ("--purge",),
                 ("--bind", "--port", "8765"), ("--bind", "localhost"),
                 ("--bind", "256.1.1.1"), ("--bind", "01.2.3.4"), ("--bind", "1.2.3"),
                 ("--bind", "::1")]
        cases += [("--port", p) for p in ("0", "65536", "abc", "-1", "1.2", "")]
        cases += [("--gateway-port", p) for p in ("0", "65536", "abc", "-1", "1.2", "")]
        cases += [("--gateway-port",), ("--gateway-port", "8765"),
                  ("--port", "9000", "--gateway-port", "09000")]
        for args in cases:
            with self.subTest(args=args):
                self.assertEqual(self.run_script(*args, ok=False).returncode, 64)
        self.assertEqual(self.state()["calls"], [])

    def test_install_creates_capped_vm_builds_image_and_renders_owner_only_plist(self):
        result = self.run_script()
        self.assertEqual(self.calls("colima", "start"), [VM_START])
        # No host directory is ever mounted; the build context reaches the VM over
        # the docker API from the checkout path, not through a mount.
        for call in self.calls("colima"):
            if "--mount" in call:
                self.assertEqual(call[call.index("--mount") + 1], "none")
        self.assertIn("up to 60 GiB of host disk (40 GiB data + 20 GiB root)", result.stdout)
        # Measured on the nearest existing parent of the (not yet created) COLIMA_HOME.
        self.assertEqual(self.state()["df_path"], str(self.home / ".local/share/ocean"))
        self.assertEqual(self.calls("docker"), [["--context", "colima-ocean-browsers", "info", "--format", "{{.Name}}"],
                                                ["--context", "colima-ocean-browsers", "build",
                                                 "--tag", "ocean-browser:latest",
                                                 str(self.repo / "ops/browser-pool")]])
        plist = self.rendered()
        self.assertEqual(plist["Label"], LABEL)
        self.assertEqual(plist["ProgramArguments"], [
            shutil.which("python3", path=self.env["PATH"]), str(self.service),
            "--host", TAILNET, "--port", "8765", "--advertise-host", TAILNET,
            "--docker", "docker --context colima-ocean-browsers",
            "--image", "ocean-browser:latest", "--seed-root", str(self.pool / "seeds"),
            "--gateway-host", TAILNET, "--gateway-port", "8768", "--min-free-gb", "5",
            "--egress-fix-command",
            "colima ssh --profile ocean-browsers -- sudo /usr/local/sbin/ocean-pool-egress apply",
            "--runtime-start-command", shlex.join(["colima", *VM_START]),
            "--runtime-stop-command", shlex.join(["env", f"LIMA_HOME={self.colima}/_lima", "limactl", "stop",
                                                  "--force", "colima-ocean-browsers"])])
        # After a reboot the service must start the VM exactly as the installer did (no host mounts).
        self.assertEqual(self.calls("colima", "start"), [VM_START])
        # pool_service.py shlex-splits --docker; it must stay one argv string.
        docker = plist["ProgramArguments"][plist["ProgramArguments"].index("--docker") + 1]
        self.assertEqual(shlex.split(docker), ["docker", "--context", "colima-ocean-browsers"])
        self.assertEqual(plist["WorkingDirectory"], str(self.pool))
        self.assertTrue(plist["KeepAlive"])
        self.assertTrue(plist["RunAtLoad"])
        for key, filename in (("StandardOutPath", "stdout.log"),
                              ("StandardErrorPath", "stderr.log")):
            self.assertEqual(plist[key], str(self.home / "Library/Logs/ocean-browser-pool" / filename))
        self.assertEqual(self.service.read_text(), "# fixture service v1\n")
        self.assertEqual(self.gateway.read_text(), "# fixture gateway v1\n")
        self.assertEqual(self.desktop.read_text(), "# fixture desktop v1\n")
        self.assertIn(f"session gateway listens on {TAILNET}:8768", result.stdout)
        for path in (self.plist, self.token_file, self.service, self.gateway):
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600, path)
        self.assertEqual(stat.S_IMODE((self.pool / "seeds").stat().st_mode), 0o700)
        self.assertIn(f"pool_url to http://{TAILNET}:8765", result.stdout)
        self.assertIn(str(self.token_file), result.stdout)
        self.assertEqual(self.state()["health_url"], f"http://{TAILNET}:8765/health")
        self.assert_no_staging()

    def test_token_is_generated_once_plumbed_by_env_and_never_printed_or_in_argv(self):
        result = self.run_script()
        token = "ab" * 32
        self.assertEqual(self.token_file.read_text(), f"OCEAN_BROWSER_POOL_TOKEN={token}\n")
        self.assertEqual(self.rendered()["EnvironmentVariables"], {
            "PATH": "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
            "COLIMA_HOME": str(self.colima),
            "OCEAN_BROWSER_POOL_TOKEN": token})
        self.assertNotIn(token, " ".join(self.rendered()["ProgramArguments"]))
        self.assertNotIn(token, result.stdout + result.stderr)
        for call in self.state()["calls"]:
            self.assertNotIn(token, " ".join(call), call)
        self.assertEqual(self.state()["health_config"],
                         f'header = "Authorization: Bearer {token}"\n')

    def test_existing_token_is_reused_and_its_mode_tightened(self):
        self.token_file.parent.mkdir(parents=True)
        self.token_file.write_text(f"# pool\nOCEAN_BROWSER_POOL_TOKEN={TOKEN}\n")
        self.token_file.chmod(0o644)
        self.run_script()
        self.assertEqual(self.calls("openssl"), [])
        self.assertEqual(self.rendered()["EnvironmentVariables"]["OCEAN_BROWSER_POOL_TOKEN"], TOKEN)
        self.assertEqual(stat.S_IMODE(self.token_file.stat().st_mode), 0o600)

    def test_malformed_token_file_fails_without_overwrite(self):
        self.token_file.parent.mkdir(parents=True)
        for content in ("OCEAN_BROWSER_POOL_TOKEN=short\n", "OTHER=x\n"):
            with self.subTest(content=content):
                self.token_file.write_text(content)
                result = self.run_script(ok=False)
                self.assertIn("no valid OCEAN_BROWSER_POOL_TOKEN", result.stderr)
                self.assertEqual(self.token_file.read_text(), content)
        self.assertEqual(self.calls("colima", "start"), [])
        self.assertFalse(self.plist.exists())

    def test_internal_disk_guard_refuses_volumes_paths_and_symlinks(self):
        lima_home = self.root / "colima-internal"
        lima_home.mkdir()
        (lima_home / "_lima").symlink_to("/Volumes/ocean-fixture-absent/lima")
        link = self.root / "colima-link"
        link.symlink_to("/Volumes/ocean-fixture-absent/colima")
        disks_home = self.root / "colima-disks-external"
        (disks_home / "_lima").mkdir(parents=True)
        (disks_home / "_lima/_disks").symlink_to("/Volumes/ocean-fixture-absent/disks")
        for colima_home in ("/Volumes/ocean-fixture-absent/colima", "/volumes/ocean-fixture-absent/colima",
                            str(link), str(lima_home), str(disks_home)):
            with self.subTest(colima_home=colima_home):
                result = self.run_script(ok=False, env=dict(self.env, COLIMA_HOME=colima_home))
                self.assertIn("under /Volumes", result.stderr)
        result = self.run_script(ok=False, env=dict(self.env, COLIMA_HOME="relative/colima"))
        self.assertIn("absolute path", result.stderr)
        self.assertEqual([c[0] for c in self.state()["calls"]], ["uname"] * 6)
        self.assertFalse(self.token_file.exists())
        self.assert_no_staging()

    def test_colima_without_mount_none_or_root_disk_is_refused(self):
        for help_text, message in (
                (COLIMA_HELP.replace(", disable with 'none'", ""), "--mount none"),
                (COLIMA_HELP.replace("--root-disk", "--rootfs"), "--root-disk")):
            with self.subTest(message=message):
                self.configure(help=help_text)
                self.assertIn(message, self.run_script(ok=False).stderr)
        self.assertEqual(self.calls("colima", "start"), [])
        self.assertFalse(self.token_file.exists())
        self.assertFalse(self.plist.exists())

    def test_free_space_preflight_counts_data_and_root_disks(self):
        self.configure(free_kib=60 * GIB_KIB - 1)
        result = self.run_script(ok=False)
        self.assertIn("up to 60 GiB (40 GiB data + 20 GiB root)", result.stderr)
        self.assertEqual(self.calls("colima", "start"), [])
        self.assertFalse(self.token_file.exists())
        self.configure(free_kib=60 * GIB_KIB)
        self.run_script()
        self.assertEqual(self.calls("colima", "start"), [VM_START])

    def test_free_space_preflight_credits_root_and_data_disks_an_existing_vm_holds(self):
        # Real Colima 0.10 layout: the data disk lives apart from the instance dir.
        lima = self.colima / "_lima"
        (lima / "colima-ocean-browsers").mkdir(parents=True)
        (lima / "_disks/colima-ocean-browsers").mkdir(parents=True)
        (lima / "_disks/colima-ocean-browsers/datadisk").touch()
        held = {"_lima/colima-ocean-browsers": 5 * GIB_KIB,
                "_lima/_disks/colima-ocean-browsers": 45 * GIB_KIB}
        self.configure(free_kib=10 * GIB_KIB, allocated_kib=held)
        self.run_script()
        self.assertEqual(sorted(c[1] for c in self.calls("du")),
                         sorted(str(lima / d) for d in ("colima-ocean-browsers",
                                                         "_disks/colima-ocean-browsers")))
        held["_lima/_disks/colima-ocean-browsers"] -= 1
        self.configure(allocated_kib=held)
        self.assertIn("needs", self.run_script(ok=False).stderr)

    def test_internal_colima_home_override_is_accepted(self):
        colima_home = self.root / "colima & internal"  # the stop command must survive sed, XML and shlex
        env = dict(self.env, COLIMA_HOME=str(colima_home))
        self.run_script(env=env)
        self.assertEqual(self.calls("colima", "start"), [VM_START])
        self.assertTrue((colima_home / "ocean-browsers/colima.yaml").exists())
        self.assertEqual(self.rendered()["EnvironmentVariables"]["COLIMA_HOME"], str(colima_home))
        self.assertIn(f"LIMA_HOME={colima_home}/_lima", shlex.split(self.rendered()["ProgramArguments"][-1]))
        self.assertFalse(self.colima.exists())
        # --purge with an override deletes the VM but leaves the operator's directory.
        self.run_script("--uninstall", "--purge", env=env)
        self.assertTrue(colima_home.is_dir())

    def test_default_colima_home_is_the_pool_s_own(self):
        result = self.run_script()
        self.assertTrue((self.colima / "ocean-browsers/colima.yaml").exists())
        self.assertEqual(self.rendered()["EnvironmentVariables"]["COLIMA_HOME"], str(self.colima))
        self.assertIn(f"under {self.colima}", result.stdout)

    def test_uninstall_without_a_colima_home_never_calls_colima(self):
        self.assertFalse(self.colima.exists())
        result = self.run_script("--uninstall", "--purge")
        self.assertEqual(self.calls("colima"), [])
        self.assertIn("If you installed with another COLIMA_HOME", result.stdout)

    def test_install_and_uninstall_wait_for_a_vm_start_the_service_began(self):
        for args in ((), ("--uninstall",)):
            with self.subTest(args=args):
                self.configure(vm_starting=3, calls=[])
                self.assertIn("Waiting for the ocean-browsers VM", self.run_script(*args).stdout)
                calls = [c for c in self.state()["calls"] if c[0] in ("pgrep", "colima") and "--help" not in c]
                self.assertEqual([c[0] for c in calls[:5]], ["pgrep"] * 4 + ["colima"])
        self.configure(pgrep_status=3, calls=[])
        self.assertIn("still starting", self.run_script("--uninstall", ok=False).stderr)
        self.assertEqual(self.calls("colima"), [])

    def test_colima_and_limactl_are_required_on_the_launch_agent_path(self):
        for tool in ("limactl", "colima"):
            (self.root / "homebrew/bin" / tool).unlink()
            self.assertIn(f"{tool} is required on the LaunchAgent PATH", self.run_script(ok=False).stderr)
        self.assertEqual(self.calls("colima", "start"), [])

    def test_colima_home_with_other_profiles_is_refused(self):
        shared = self.root / "shared-colima"
        for other in ("ci/colima.yaml", "_lima/colima-ci2/lima.yaml", "default/MOVED.txt"):
            with self.subTest(other=other):
                shutil.rmtree(shared, ignore_errors=True)
                (shared / other).parent.mkdir(parents=True)
                (shared / other).touch()
                (shared / "_lima/_disks").mkdir(parents=True, exist_ok=True)  # Colima's own dirs are fine
                result = self.run_script(ok=False, env=dict(self.env, COLIMA_HOME=str(shared)))
                self.assertIn("also holds other Colima profiles", result.stderr)
                self.assertIn(Path(other).parts[-2], result.stderr)
        # The default home is guarded the same way.
        (self.colima / "ci").mkdir(parents=True)
        self.assertIn("(ci)", self.run_script(ok=False).stderr)
        self.assertEqual(self.calls("colima"), [])
        self.assertFalse(self.token_file.exists())
        # Purge never deletes a home that holds another profile.
        self.run_script("--uninstall", "--purge")
        self.assertTrue((self.colima / "ci").is_dir())

    def test_bind_guard(self):
        for state, message in (({"tailscale_status": 1}, "pass --bind"),
                               ({"tailscale_ip": "0.0.0.0"}, "pass --bind"),
                               ({"tailscale_ip": "not-an-ip"}, "pass --bind")):
            with self.subTest(state=state):
                self.configure(**state)
                self.assertIn(message, self.run_script(ok=False).stderr)
                self.configure(tailscale_status=0, tailscale_ip=TAILNET)
        self.assertEqual(self.calls("colima"), [])
        self.assertFalse(self.plist.exists())

    def test_explicit_bind_skips_tailscale(self):
        self.configure(tailscale_status=1)
        self.run_script("--bind", "127.0.0.1", "--port", "08767")
        argv = self.rendered()["ProgramArguments"]
        self.assertEqual(argv[argv.index("--host") + 1], "127.0.0.1")
        self.assertEqual(argv[argv.index("--port") + 1], "8767")
        self.assertEqual(argv[argv.index("--advertise-host") + 1], "127.0.0.1")
        self.assertEqual(argv[argv.index("--gateway-host") + 1], "127.0.0.1")
        self.assertEqual(self.calls("tailscale"), [])

    def test_every_interface_only_when_explicit_and_advertises_tailnet(self):
        result = self.run_script("--bind", "0.0.0.0")
        self.assertIn("every interface", result.stderr)
        argv = self.rendered()["ProgramArguments"]
        self.assertEqual(argv[argv.index("--host") + 1], "0.0.0.0")
        self.assertEqual(argv[argv.index("--advertise-host") + 1], TAILNET)
        self.assertEqual(argv[argv.index("--gateway-host") + 1], TAILNET)
        self.configure(tailscale_status=1)
        self.assertIn("needs a Tailscale", self.run_script("--bind", "0.0.0.0", ok=False).stderr)

    def test_second_install_converges_without_duplicates(self):
        self.run_script()
        first_plist = self.plist.read_bytes()
        first_token = self.token_file.read_text()
        self.run_script()
        self.assertEqual(self.calls("colima", "start"), [VM_START])
        self.assertEqual(self.calls("openssl"), [["rand", "-hex", "32"]])
        self.assertEqual(self.token_file.read_text(), first_token)
        self.assertEqual(self.plist.read_bytes(), first_plist)
        self.assertEqual(len([c for c in self.calls("docker") if c[2] == "build"]), 2)
        self.assertEqual(len(self.calls("launchctl", "bootout")), 1)
        self.assertEqual(self.state()["bootstraps"], 2)
        self.assertTrue(self.state()["loaded"])
        self.assertEqual(sorted(p.name for p in self.plist.parent.iterdir()), [self.plist.name])
        self.assert_no_staging()

    def test_running_vm_with_wrong_shape_is_restarted_with_caps(self):
        self.configure(vm={"status": "Running", "cpus": 4, "memory": 8 << 30, "runtime": "docker"})
        self.run_script()
        self.assertEqual([c for c in self.calls("colima") if c[0] in ("stop", "start")],
                         [["stop", "--profile", "ocean-browsers"], VM_START])

    def test_stopped_vm_is_started_with_caps(self):
        self.configure(vm={"status": "Stopped", "cpus": 4, "memory": 8 << 30, "runtime": "docker"})
        self.run_script()
        self.assertEqual(self.calls("colima", "start"), [VM_START])
        self.assertEqual(self.calls("colima", "stop"), [])

    def test_vm_or_build_failure_stops_before_supervision(self):
        for state in ({"start_failure": True}, {"build_failure": True}):
            with self.subTest(state=state):
                self.configure(**state)
                self.run_script(ok=False)
                self.configure(start_failure=False, build_failure=False)
        self.assertEqual(self.calls("launchctl", "bootstrap"), [])
        self.assertFalse(self.plist.exists())
        self.assert_no_staging()

    def test_failed_health_on_first_install_removes_supervision(self):
        self.configure(health_status=503)
        result = self.run_script(ok=False)
        self.assertIn("did not answer HTTP 200", result.stderr)
        self.assertFalse(self.plist.exists())
        self.assertFalse(self.service.exists())
        self.assertFalse(self.gateway.exists())
        self.assertFalse(self.desktop.exists())
        self.assertFalse(self.state()["loaded"])
        self.assert_no_staging()

    def test_failed_health_on_upgrade_restores_previous_plist_and_service(self):
        self.run_script()
        previous = self.plist.read_bytes()
        (self.repo / "ops/browser-pool/pool_service.py").write_text("# fixture service v2\n")
        (self.repo / "ops/browser-pool/gateway.py").write_text("# fixture gateway v2\n")
        (self.repo / "ops/browser-pool/desktop_actions.py").write_text("# fixture desktop v2\n")
        self.configure(health_status=503)
        self.run_script("--port", "8799", ok=False)
        self.assertEqual(self.plist.read_bytes(), previous)
        self.assertEqual(self.service.read_text(), "# fixture service v1\n")
        self.assertEqual(self.gateway.read_text(), "# fixture gateway v1\n")
        self.assertEqual(self.desktop.read_text(), "# fixture desktop v1\n")
        self.assertTrue(self.state()["loaded"])
        self.assertEqual(self.state()["active_port"], "8765")
        self.assert_no_staging()

    def test_gateway_port_is_rendered_and_must_be_owned_by_the_job(self):
        self.run_script("--gateway-port", "09001")
        argv = self.rendered()["ProgramArguments"]
        self.assertEqual(argv[argv.index("--gateway-port") + 1], "9001")
        self.assertEqual(self.state()["active_gateway_port"], "9001")
        previous = self.plist.read_bytes()
        self.configure(gateway_unbound=True)
        result = self.run_script("--gateway-port", "9002", ok=False)
        self.assertIn("did not answer HTTP 200", result.stderr)
        self.assertEqual(self.plist.read_bytes(), previous)
        self.assertEqual(self.state()["active_gateway_port"], "9001")
        self.assert_no_staging()

    def test_every_pool_module_the_service_imports_is_installed(self):
        # The real sources: an import the installer does not copy works in the
        # checkout and fails only on an installed pool.
        installed = set(re.search(r"^POOL_FILES=\((.*)\)$", SOURCE.read_text(), re.M).group(1).split())
        needed, queue = set(), ["pool_service.py"]
        while queue:
            name = queue.pop()
            if name in needed:
                continue
            needed.add(name)
            for node in ast.walk(ast.parse((EGRESS.parent / name).read_text())):
                modules = ([alias.name for alias in node.names] if isinstance(node, ast.Import)
                           else [node.module or ""] if isinstance(node, ast.ImportFrom) else [])
                queue += [f"{module}.py" for module in modules if (EGRESS.parent / f"{module}.py").exists()]
        self.assertIn("desktop_actions.py", needed)
        self.assertEqual(installed, needed)

    def test_missing_gateway_source_is_refused_before_changes(self):
        (self.repo / "ops/browser-pool/gateway.py").unlink()
        self.assertIn("gateway.py", self.run_script(ok=False).stderr)
        self.assertEqual(self.calls("colima", "start"), [])
        self.assertFalse(self.token_file.exists())

    def test_foreign_listener_on_either_port_restores_previous_supervision(self):
        self.run_script()
        previous = self.plist.read_bytes()
        for port in ("8765", "8768"):
            with self.subTest(port=port):
                self.configure(foreign_ports=[port])
                result = self.run_script(ok=False)
                self.assertIn(f"another process listens on port {port}", result.stderr)
                self.assertEqual(self.plist.read_bytes(), previous)
                self.assertTrue(self.state()["loaded"])
                self.assert_no_staging()
        self.assertEqual(self.state()["bootstraps"], 3)  # first install + one recovery per case

    def provision_block(self):
        """The one provision entry's script, read back the way YAML would, in either style."""
        lines = (self.colima / "ocean-browsers/colima.yaml").read_text().splitlines()
        self.assertEqual([l for l in lines if l.startswith("provision:")], ["provision:"])
        start = lines.index("provision:") + 1
        stop = next(i for i in range(start, len(lines)) if lines[i] and not lines[i][0].isspace())
        block = lines[start:stop]
        self.assertEqual([l.strip() for l in block if l.lstrip().startswith("- ")], ["- mode: ready"])
        script_at = next(i for i, l in enumerate(block) if l.strip() in ("script: |", "script: |-"))
        indent = len(block[script_at + 1]) - len(block[script_at + 1].lstrip())
        return "\n".join(l[indent:] for l in block[script_at + 1:]).rstrip("\n")

    def test_egress_firewall_is_provisioned_for_every_vm_start_and_applied_now(self):
        self.run_script()
        script = self.provision_block()
        # The same script runs now (over colima ssh) and on every later VM start.
        self.assertEqual(self.state()["provision_runs"], [script + "\n"])
        mark, rest = script.split("\n", 1)
        self.assertEqual(mark, MARK + hashlib.sha256(rest.encode()).hexdigest())
        body = script.split("<<'OCEAN_POOL_EGRESS'\n", 1)[1].split("\nOCEAN_POOL_EGRESS\n", 1)
        self.assertEqual(body[0] + "\n", EGRESS.read_text())
        self.assertEqual(body[1], f"sudo chmod 0755 {EGRESS_BIN}\nsudo {EGRESS_BIN} apply")
        self.assertIn(["ssh", "--profile", "ocean-browsers", "--", "sudo", EGRESS_BIN, "check"],
                      self.calls("colima", "ssh"))
        yaml = (self.colima / "ocean-browsers/colima.yaml").read_text()
        self.assertNotIn("provision: null", yaml)
        self.assertTrue(yaml.startswith("# Number of CPUs"))
        self.assertIn("sshConfig: true", yaml)
        # The check needs the image (its box probes DNS + TCP 443), and runs before any box.
        calls = [c for c in self.state()["calls"] if c[0] in ("colima", "docker", "launchctl")]
        build = next(i for i, c in enumerate(calls) if c[:4] == ["docker", "--context", "colima-ocean-browsers", "build"])
        apply_now = next(i for i, c in enumerate(calls) if c[:2] == ["colima", "ssh"] and c[-2:] == ["sh", "-s"])
        last_ssh = max(i for i, c in enumerate(calls) if c[:2] == ["colima", "ssh"])
        bootstrap = next(i for i, c in enumerate(calls) if c[:2] == ["launchctl", "bootstrap"])
        self.assertLess(build, apply_now)
        self.assertLess(last_ssh, bootstrap)

    def test_egress_provision_reruns_converge_without_duplicates(self):
        self.run_script()
        first = (self.colima / "ocean-browsers/colima.yaml").read_bytes()
        self.run_script()
        self.assertEqual((self.colima / "ocean-browsers/colima.yaml").read_bytes(), first)
        self.assertEqual(len(self.state()["provision_runs"]), 2)

    def test_rerun_after_colima_rewrote_the_config_recognises_its_own_entry(self):
        self.run_script()
        script = self.provision_block()
        # A reboot: the VM is stopped, so this run starts it and Colima re-saves colima.yaml.
        self.configure(vm=dict(self.state()["vm"], status="Stopped"))
        self.run_script()
        self.assertEqual(self.state()["colima_rewrites"], 1)
        rewritten = (self.colima / "ocean-browsers/colima.yaml").read_text()
        self.assertIn("      script: |-", rewritten)  # Colima's style, left as Colima saved it
        self.assertEqual(self.provision_block(), script)
        self.configure(vm=dict(self.state()["vm"], status="Stopped"))
        self.run_script()
        self.assertEqual(self.provision_block(), script)

    def test_updated_egress_script_replaces_its_own_entry_in_colima_style(self):
        self.run_script()
        self.configure(vm=dict(self.state()["vm"], status="Stopped"))
        self.run_script()  # leaves the entry in Colima's re-encoded style
        (self.repo / "ops/browser-pool/ocean-pool-egress").write_text(EGRESS.read_text() + "# v2\n")
        self.run_script()
        script = self.provision_block()
        self.assertIn("# v2\nOCEAN_POOL_EGRESS", script)
        self.assertEqual(script + "\n", self.state()["provision_runs"][-1])

    def test_foreign_provision_entries_are_not_overwritten(self):
        foreign = "  - mode: system\n    script: echo mine"
        ours_too = foreign + "\n  - mode: ready\n    script: |\n      " + MARK + "0\n      true"
        for entries in (foreign, ours_too):
            with self.subTest(entries=entries):
                custom = COLIMA_YAML.replace("provision: null", "provision:\n" + entries)
                config = self.colima / "ocean-browsers/colima.yaml"
                config.parent.mkdir(parents=True, exist_ok=True)
                config.write_text(custom)
                self.configure(vm=None)
                result = self.run_script(ok=False)
                self.assertIn("provision entries this installer did not write", result.stderr)
                self.assertIn("echo mine", config.read_text())
                self.assertNotIn("OCEAN_POOL_EGRESS", config.read_text())
        # Only the read-only identity probe ran in the guest; nothing was applied.
        self.assertEqual({tuple(c) for c in self.calls("colima", "ssh")},
                         {("ssh", "--profile", "ocean-browsers", "--", "hostname")})
        self.assertFalse(self.plist.exists())

    def test_egress_apply_or_check_failure_stops_before_any_box(self):
        for state, message in (({"egress_apply_failure": True}, "Cannot apply the box egress firewall"),
                               ({"egress_check_failure": True}, "boxes cannot reach the internet")):
            with self.subTest(state=state):
                self.configure(**state)
                self.assertIn(message, self.run_script(ok=False).stderr)
                self.configure(egress_apply_failure=False, egress_check_failure=False)
        self.assertEqual(self.calls("launchctl", "bootstrap"), [])
        self.assertFalse(self.plist.exists())

    def test_missing_colima_config_is_refused(self):
        self.configure(no_colima_yaml=True)
        self.assertIn("did not write", self.run_script(ok=False).stderr)
        # Only the read-only identity probe ran in the guest; nothing was applied.
        self.assertEqual(self.calls("colima", "ssh"), [["ssh", "--profile", "ocean-browsers", "--", "hostname"]])
        self.assertFalse(self.plist.exists())

    def test_plist_lets_a_full_pool_drain_and_installer_waits_for_it(self):
        self.run_script()
        self.assertEqual(self.rendered()["ExitTimeOut"], 180)
        # A drain longer than 60 s (but inside ExitTimeOut) must not be called stuck.
        self.configure(unload_polls=70)
        self.run_script("--uninstall")
        self.assertFalse(self.state()["loaded"])

    def test_running_vm_that_mounts_host_directories_is_restarted_without_mounts(self):
        self.run_script()
        lima_yaml = self.colima / "_lima/colima-ocean-browsers/lima.yaml"
        lima_yaml.write_text('mounts:\n    - location: "~"\n      writable: true\n')
        self.run_script()
        self.assertEqual([c[0] for c in self.calls("colima") if c[0] in ("stop", "start")],
                         ["start", "stop", "start"])
        self.assertIn("mounts: []", lima_yaml.read_text())

    def test_vm_that_still_mounts_after_start_is_refused(self):
        self.configure(start_mounts='mounts:\n    - location: "~"')
        result = self.run_script(ok=False)
        self.assertIn("still mounts host directories", result.stderr)
        self.assertEqual(self.calls("docker"), [])
        self.assertFalse(self.plist.exists())

    def test_vm_answering_as_another_vm_is_refused_before_root_commands_or_build(self):
        # Live on a shared Colima network: the profile's SSH reached another VM.
        for key, value in (("guest_hostname", "colima-ci2"), ("engine_name", "colima-ci2")):
            with self.subTest(key=key):
                self.configure(**{key: value}, vm=None, calls=[])
                result = self.run_script(ok=False)
                self.assertIn("does not reach the ocean-browsers VM", result.stderr)
                self.assertFalse([c for c in self.calls("docker") if c[2] == "build"])
                self.assertFalse([c for c in self.calls("colima", "ssh") if c[-2:] == ["sh", "-s"]])
                self.assertEqual(self.calls("launchctl", "bootstrap"), [])
                self.assertFalse(self.plist.exists())
                self.configure(**{key: "colima-ocean-browsers"})

    def test_uninstall_stops_without_guest_commands_when_the_vm_is_not_provably_ours(self):
        self.run_script()
        self.configure(guest_hostname="colima-ci2")
        result = self.run_script("--uninstall")
        self.assertIn("without guest commands", result.stderr)
        self.assertEqual(self.calls("limactl"), [["stop", "--force", "colima-ocean-browsers"]])
        self.assertIn(["context", "rm", "--force", "colima-ocean-browsers"], self.calls("docker"))
        self.assertEqual(self.calls("colima", "stop"), [])  # it runs systemctl in the guest, even with --force

    def test_uninstall_unloads_agent_and_stops_vm_but_keeps_token(self):
        self.run_script()
        result = self.run_script("--uninstall")
        self.assertIn("Stopped the ocean-browsers VM", result.stdout)
        self.assertFalse(self.plist.exists())
        self.assertFalse(self.state()["loaded"])
        self.assertEqual(self.calls("colima", "stop"), [["stop", "--profile", "ocean-browsers"]])
        self.assertEqual(self.calls("colima", "delete"), [])
        self.assertTrue(self.token_file.exists())
        self.assertTrue(self.service.exists())
        self.assert_no_staging()

    def test_uninstall_purge_deletes_vm_pool_files_and_token(self):
        self.run_script()
        self.assertTrue((self.colima / "ocean-browsers/colima.yaml").exists())
        kept = self.plist.parent / ".ocean-browser-pool.backup.KEPT01"
        kept.write_text("token-bearing backup")
        self.run_script("--uninstall", "--purge")
        self.assertFalse(kept.exists())
        self.assertEqual(self.calls("colima", "delete"),
                         [["delete", "--force", "--data", "--profile", "ocean-browsers"]])
        for path in (self.plist, self.pool, self.token_file):
            self.assertFalse(path.exists(), path)
        self.assertFalse((self.colima / "_lima/_disks/colima-ocean-browsers").exists())
        # The default COLIMA_HOME existed only for this VM.
        self.assertFalse(self.colima.exists())

    def test_uninstall_purge_removes_a_data_disk_colima_delete_left_behind(self):
        # Seen live: after a first start that never finished, `colima delete --data`
        # removed the VM but left its 40 GiB data disk.
        disk = self.colima / "_lima/_disks/colima-ocean-browsers"
        disk.mkdir(parents=True)
        (disk / "datadisk").touch()
        self.run_script("--uninstall", "--purge")
        self.assertFalse(disk.exists())

    def test_uninstall_without_vm_or_agent_is_a_no_op(self):
        self.run_script("--uninstall")
        self.assertEqual(self.calls("colima", "stop"), [])
        self.assertEqual(self.calls("launchctl", "bootout"), [])

    def test_live_lock_and_non_macos_are_refused(self):
        lock = self.home / ".local/share/ocean/.browser-pool-install-lock"
        lock.mkdir(parents=True)
        self.assertIn("owns", self.run_script(ok=False).stderr)
        self.assertTrue(lock.exists())
        lock.rmdir()
        self.configure(platform="Linux")
        self.assertIn("requires macOS", self.run_script(ok=False).stderr)
        self.assertEqual(self.calls("colima"), [])


FAKE_VM = r'''
import json, os, pathlib, sys
path = pathlib.Path(os.environ["EGRESS_FIXTURE_STATE"])
state = json.loads(path.read_text())
name = pathlib.Path(sys.argv[0]).name
args = sys.argv[1:]
def end(code=0, text=None):
    path.write_text(json.dumps(state))
    if text is not None:
        print(text)
    sys.exit(code)
if name == "timeout":
    state["timeouts"].append(args[0])
    path.write_text(json.dumps(state))
    os.execvp(args[1], args[1:])
if name == "docker":
    state["docker"].append(args)
    if args[:2] == ["network", "create"]:
        end(1 if state.get("subnet_taken") and len(state["docker"]) == 1 else 0)
    if args[0] == "run":
        end(0 if state.get("internet", True) else 1)
    if args[:2] == ["network", "rm"]:
        end()
    end(98)
assert args[0] == "-w", args
args = args[1:]
chains = state["chains6" if name == "ip6tables" else "chains"]
if args[:2] == ["-n", "-L"]:
    end(0 if args[2] in chains else 1)
op, chain, rest = args[0], args[1], args[2:]
if op not in ("-C", "-S"):
    state["writes"].append([name] + args)
if chain not in chains and op != "-N":
    end(1)
rule = " ".join(rest)
if op == "-N":
    if chain in chains:
        end(1)
    chains[chain] = []
    end()
if op == "-X":
    if chains[chain] or any(r.endswith("-j " + chain) for rules in chains.values() for r in rules):
        end(1)  # like iptables: only an empty, unreferenced chain can go
    del chains[chain]
    end()
if op == "-F":
    chains[chain] = []
    end()
if op == "-A":
    chains[chain].append(rule)
    end()
if op == "-I":
    assert rest[0] == "1", rest
    chains[chain].insert(0, " ".join(rest[1:]))
    end()
if op == "-D":
    if rule not in chains[chain]:
        end(1)
    chains[chain].remove(rule)
    end()
if op == "-C":
    end(0 if rule in chains[chain] else 1)
if op == "-S":
    end(0, "\n".join([f"-N {chain}"] + [f"-A {chain} {r}" for r in chains[chain]]))
end(2)
'''

BLOCKED = ("192.168.5.0/24", "100.64.0.0/10", "10.0.0.0/8", "172.16.0.0/12",
           "192.168.0.0/16", "169.254.0.0/16", "127.0.0.0/8")
ESTABLISHED = "-m conntrack --ctstate ESTABLISHED,RELATED -j RETURN"
IN_RULES = [ESTABLISHED, "-j DROP"]


def fwd_rules(*resolvers):
    dns = [f"-d {ip}/32 -p {proto} --dport 53 -j RETURN" for ip in resolvers for proto in ("udp", "tcp")]
    return [ESTABLISHED] + dns + [f"-d {net} -j DROP" for net in BLOCKED]


class EgressFirewall(unittest.TestCase):
    """ocean-pool-egress against a fake iptables that models chains and rule order,
    a fake docker for the internet check, and fixture resolv.conf files."""

    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="pool-egress-")
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        fake_bin = root / "bin"
        fake_bin.mkdir()
        fake = fake_bin / "fake"
        fake.write_text(f"#!{sys.executable}\n" + FAKE_VM)
        fake.chmod(0o755)
        for name in ("iptables", "ip6tables", "docker", "timeout"):
            (fake_bin / name).symlink_to(fake)
        self.etc_resolv = root / "etc-resolv.conf"
        self.systemd_resolv = root / "systemd-resolv.conf"
        self.script = root / "ocean-pool-egress"
        self.script.write_text(EGRESS.read_text().replace(
            "/run/systemd/resolve/resolv.conf", str(self.systemd_resolv)).replace(
            "/etc/resolv.conf", str(self.etc_resolv)))
        self.state_file = root / "vm.json"
        self.layout_systemd("192.168.5.2")
        # What dockerd leaves: DOCKER-USER, jumped to first from FORWARD.
        self.write_state({"INPUT": ["-i lo -j ACCEPT"], "FORWARD": ["-j DOCKER-USER", "-j DOCKER-FORWARD"],
                          "DOCKER-USER": [], "DOCKER-FORWARD": []})
        self.env = dict(os.environ, PATH=f"{fake_bin}:/usr/bin:/bin",
                        EGRESS_FIXTURE_STATE=str(self.state_file))

    def layout_systemd(self, upstream):
        """Ubuntu with systemd-resolved: the stub in /etc, the real upstream in /run."""
        self.etc_resolv.write_text("nameserver 127.0.0.53\noptions edns0 trust-ad\nsearch .\n")
        self.systemd_resolv.write_text(f"# managed by systemd-resolved\nnameserver {upstream}\n")

    def layout_plain(self, *servers):
        """No systemd-resolved: /etc/resolv.conf names the upstreams itself."""
        self.etc_resolv.write_text("".join(f"nameserver {s}\n" for s in servers))
        self.systemd_resolv.unlink(missing_ok=True)

    def write_state(self, chains, **extra):
        self.state_file.write_text(json.dumps(dict(
            {"chains": chains, "chains6": {"INPUT": [], "FORWARD": []},
             "writes": [], "docker": [], "timeouts": []}, **extra)))

    def state(self):
        return json.loads(self.state_file.read_text())

    def configure(self, **values):
        state = self.state()
        state.update(values)
        self.state_file.write_text(json.dumps(state))

    def run_egress(self, *args):
        return subprocess.run(["sh", str(self.script), *args], env=self.env,
                              capture_output=True, text=True)

    def active(self, prefix, parent):
        jumps = [r for r in self.state()["chains"][parent] if f"-j {prefix}-" in r]
        self.assertEqual(len(jumps), 1, jumps)
        self.assertEqual(self.state()["chains"][parent][0], jumps[0])
        return self.state()["chains"][jumps[0].rsplit(" ", 1)[1]]

    def test_systemd_resolved_layout_allows_dns_only_to_its_upstream(self):
        # Colima 0.10 (vz, Lima user-v2): stub 127.0.0.53, upstream the gateway 192.168.5.2.
        self.assertEqual(self.run_egress("apply").returncode, 0)
        self.assertEqual(self.active("OCEAN-POOL-FWD", "DOCKER-USER"), fwd_rules("192.168.5.2"))
        self.assertEqual(self.active("OCEAN-POOL-IN", "INPUT"), IN_RULES)
        self.assertEqual(self.state()["chains"]["INPUT"][1:], ["-i lo -j ACCEPT"])
        self.assertEqual(self.state()["chains6"], {"INPUT": ["-i obp+ -j DROP"],
                                                   "FORWARD": ["-i obp+ -j DROP"]})
        self.assertEqual(self.run_egress("check").returncode, 0)

    def test_plain_resolv_conf_layout_uses_its_ipv4_non_loopback_servers(self):
        # QEMU slirp style: 192.168.5.3. Loopback and IPv6 upstreams need no FORWARD rule.
        self.layout_plain("192.168.5.3", "127.0.0.1", "fd00::3", "192.168.5.3")
        self.assertEqual(self.run_egress("apply").returncode, 0)
        self.assertEqual(self.active("OCEAN-POOL-FWD", "DOCKER-USER"), fwd_rules("192.168.5.3"))

    def test_dns_rules_come_before_the_drop_of_their_network(self):
        self.run_egress("apply")
        rules = self.active("OCEAN-POOL-FWD", "DOCKER-USER")
        self.assertLess(rules.index("-d 192.168.5.2/32 -p udp --dport 53 -j RETURN"),
                        rules.index("-d 192.168.5.0/24 -j DROP"))
        self.assertNotIn("-d 192.168.5.2/32 -j RETURN", rules)

    def test_resolver_change_fails_check_and_apply_swaps_in_new_rules(self):
        self.run_egress("apply")
        self.layout_systemd("192.168.5.9")
        self.assertEqual(self.run_egress("check").returncode, 1)
        self.assertEqual(self.run_egress("apply").returncode, 0)
        self.assertEqual(self.active("OCEAN-POOL-FWD", "DOCKER-USER"), fwd_rules("192.168.5.9"))
        # The retired generation is gone; only one jump remains.
        self.assertEqual(sorted(c for c in self.state()["chains"] if c.startswith("OCEAN-POOL-FWD")),
                         ["OCEAN-POOL-FWD-B"])

    def test_swap_never_leaves_pool_traffic_without_a_full_rule_set(self):
        self.run_egress("apply")
        self.configure(writes=[])
        self.layout_systemd("192.168.5.9")
        self.run_egress("apply")
        writes = [w[1:] for w in self.state()["writes"] if w[0] == "iptables"]
        insert_new = writes.index(["-I", "DOCKER-USER", "1", "-i", "obp+", "-j", "OCEAN-POOL-FWD-B"])
        drop_old = writes.index(["-D", "DOCKER-USER", "-i", "obp+", "-j", "OCEAN-POOL-FWD-A"])
        last_rule = max(i for i, w in enumerate(writes) if w[:2] == ["-A", "OCEAN-POOL-FWD-B"])
        self.assertLess(last_rule, insert_new)
        self.assertLess(insert_new, drop_old)
        self.assertNotIn(["-F", "OCEAN-POOL-FWD-A"], writes[:insert_new])

    def test_reapply_changes_nothing_and_never_duplicates(self):
        self.run_egress("apply")
        before = self.state()
        self.configure(writes=[])
        result = self.run_egress("apply")
        self.assertEqual(result.returncode, 0)
        self.assertIn("already in place", result.stdout)
        self.assertEqual(self.state()["writes"], [])
        self.assertEqual(self.state()["chains"], before["chains"])

    def test_check_fails_on_drift_and_apply_restores_exact_rules(self):
        self.run_egress("apply")
        good = self.state()["chains"]
        fwd = fwd_rules("192.168.5.2")
        drifts = {
            "missing drop": {"OCEAN-POOL-FWD-A": fwd[:3] + fwd[4:]},
            "extra accept": {"OCEAN-POOL-FWD-A": ["-j ACCEPT"] + fwd},
            "input open": {"OCEAN-POOL-IN-A": IN_RULES[:1]},
            "jump lost": {"DOCKER-USER": []},
            "jump doubled": {"DOCKER-USER": ["-i obp+ -j OCEAN-POOL-FWD-A"] * 2},
            "input jump lost": {"INPUT": ["-i lo -j ACCEPT"]},
        }
        for name, drift in drifts.items():
            with self.subTest(name):
                self.write_state(dict(good, **drift))
                self.assertEqual(self.run_egress("check").returncode, 1)
                self.assertEqual(self.run_egress("apply").returncode, 0)
                self.assertEqual(self.active("OCEAN-POOL-FWD", "DOCKER-USER"), fwd)
                self.assertEqual(self.active("OCEAN-POOL-IN", "INPUT"), IN_RULES)
                self.assertEqual(self.run_egress("check").returncode, 0)
        self.write_state(good)
        state = self.state()
        state["chains6"]["FORWARD"] = []
        self.state_file.write_text(json.dumps(state))
        self.assertEqual(self.run_egress("check").returncode, 1)

    def test_check_runs_a_pool_style_box_to_the_internet_and_cleans_up(self):
        self.run_egress("apply")
        self.configure(subnet_taken=True)
        self.assertEqual(self.run_egress("check").returncode, 0)
        calls = self.state()["docker"]
        creates = [c for c in calls if c[:2] == ["network", "create"]]
        self.assertEqual(len(creates), 2)  # retried after a subnet clash
        create = creates[-1]
        net = create[-1]
        self.assertRegex(create[create.index("--subnet") + 1], r"^10\.213\.\d{1,3}\.0/24$")
        self.assertRegex(create[create.index("--opt") + 1],
                         r"^com\.docker\.network\.bridge\.name=obp-[0-9a-f]{11}$")
        run = next(c for c in calls if c[0] == "run")
        self.assertEqual(run[:6], ["run", "--rm", "--pull", "never", "--network", net])
        self.assertEqual(run[-1], "example.com")
        self.assertIn("443", " ".join(run))
        self.assertEqual(calls[-1], ["network", "rm", net])
        self.assertEqual(self.state()["timeouts"], ["30"])

    def test_check_fails_when_boxes_cannot_reach_the_internet(self):
        self.run_egress("apply")
        self.configure(internet=False)
        result = self.run_egress("check", "pool-check.example")
        self.assertEqual(result.returncode, 1)
        self.assertIn("cannot resolve pool-check.example", result.stderr)
        self.assertEqual(self.state()["docker"][-1][:2], ["network", "rm"])

    def test_check_with_missing_rules_does_not_start_a_box(self):
        self.assertEqual(self.run_egress("check").returncode, 1)
        self.assertEqual(self.state()["docker"], [])

    def test_without_docker_user_both_fail_loudly(self):
        for chains in ({"INPUT": [], "FORWARD": []},
                       {"INPUT": [], "FORWARD": [], "DOCKER-USER": []}):
            with self.subTest(chains=chains):
                self.write_state(chains)
                self.assertEqual(self.run_egress("check").returncode, 1)
                result = self.run_egress("apply")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("iptables backend", result.stderr)

    def test_unknown_action_is_a_usage_error(self):
        self.assertEqual(self.run_egress("flush").returncode, 64)
        self.assertEqual(self.state()["writes"], [])

if __name__ == "__main__":
    unittest.main()
