# Runtime installers honor the rust-toolchain.toml pin

- worktree: `factory/301-daemon-and-tui-installers-bypass-d9c36f`
- date: 2026-12-03
- time: 21:39 UTC
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: bugfix
- area: `platform/ocean-os/ops/install-ocean-daemon.sh`, `platform/ocean-os/ops/install-ocean-tui.sh`, `platform/ocean-os/deploy/ocean-daemon.sh`, `platform/ocean-os/deploy/dev.risingtides.ocean-daemon.plist`; issue #301
- validation: `bash -n` on the three shell scripts and `plutil -lint` on the plist passed; `PYTHONDONTWRITEBYTECODE=1 python3 ops/test_install_ocean_daemon.py` ran 15 tests, all OK, including the new `ToolchainPinContract`; the new contract fails against the four pre-change files, confirming it detects the regression; `git diff --check` passed

All four `PATH` values dropped `~/.rustup/toolchains/stable-aarch64-apple-darwin/bin`
and kept `~/.cargo/bin`, so rustup's proxies select the pinned `1.97.0` channel
from `platform/ocean-os/rust-toolchain.toml` instead of whatever `stable`
happens to be installed. CI already built with the pin; the shipped daemon and
TUI now use the same compiler. The entry was also dead weight on hosts whose
stable toolchain directory has a different name (Intel Macs), and the daemon's
launchd `PATH` no longer advertises a compiler directory to its tool calls.

`ops/test_install_ocean_daemon.py` gained `ToolchainPinContract`, a non-live
source contract over the four files: no `.rustup/toolchains/` entry, the
`.cargo/bin` proxies come first, and the shell scripts keep the inherited
`$PATH`. `platform/ocean-os/AGENTS.md` and `platform/ocean-os/ops/README.md`
record the contract.

No live installation, service operation, or credential read was performed.
