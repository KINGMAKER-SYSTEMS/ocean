# Ocean VM phone box: a disposable Android phone per agent session

Status: design proposal with an offline-tested prototype (`ops/phone-pool/`).
Nothing here has been run against a real VM, image or device yet. Every
claim about Colima, the kernel and redroid is a paper claim until the
stage 0 proof commands (section 7) pass on the real VM.
Date: 2026-12-21.

## 1. What we want

Agents already get a disposable computer from the browser pool
(`ops/browser-pool/`): one Docker container per session with Chromium on an
Xvfb desktop, CDP on 9222 and noVNC on 6080, leased by `PoolService` in
`pool_service.py`, inside a capped Colima VM (issue #1979: 48 GB RAM, 12 CPU,
40 GB disk; 2 GB and 1.5 CPU per container).

The phone box is the same idea for Android:

- an agent asks the pool for a phone and gets one that nobody else uses;
- the agent drives it (tap, swipe, type, key, screenshot, open a URL, read the
  screen's UI tree, later install an APK);
- the operator watches it next to the desktop boxes and can take over, with
  the same view-only and control split;
- the phone is deleted when the lease ends or expires, and nothing of the host
  is visible inside it.

The pool hosts are Apple Silicon Macs running Colima (arm64 Linux guest).

## 2. Options

Evidence key: **[verified]** means checked against a source document (a
package list, a manifest, a README, upstream code) or a local command such
as `colima start --help` in this session. It does **not** mean proven
inside a running Colima VM; nothing has been run there yet (section 7,
stage 0). **[unverified]** means a claim we could not check, which stage 0
or 1 must measure.

### (a) redroid: Android in a container (recommended)

redroid runs AOSP's userspace as a container on the host's Linux kernel. It
needs the kernel's binder driver; ashmem is optional because Android can use
memfd instead.

- Images: `redroid/redroid` publishes Android 8.1 to 16, with `_64only`
  variants for 12 to 16, for both arm64 and amd64 [verified:
  https://github.com/remote-android/redroid-doc]. The arm64
  `14.0.0_64only-240527` image is about 675 MB compressed [verified: Docker Hub
  tag API, https://hub.docker.com/v2/repositories/redroid/redroid/tags].
- License: redroid is Apache-2.0 [verified: redroid-doc README]. Images are
  AOSP, with no Google apps, so they can be pulled and run without a Google
  license.
- Run contract: `docker run --privileged ... -p 5555:5555 redroid/redroid:<tag>`
  plus `androidboot.*` arguments for width, height, dpi, fps,
  `use_memfd` and `redroid_gpu_mode` (default `guest`, software rendering)
  [verified: redroid-doc README]. The README says "Should NOT expose adb port
  on public network". It does not document a way to run without
  `--privileged`, and community guides call it required [verified:
  https://deepwiki.com/remote-android/redroid-doc/2.4-debian-deployment].
- Host kernel: Ubuntu hosts install `linux-modules-extra-$(uname -r)` and run
  `modprobe binder_linux devices="binder,hwbinder,vndbinder"` [verified:
  redroid-doc README].
- ashmem: removed from mainline Linux in 5.18 in favour of memfd [verified:
  https://lkml.iu.edu/2203.1/09240.html]. We pass
  `androidboot.use_memfd=true` and do not need ashmem.

**Does Colima's VM kernel have binder?** Not by default, but it is one package
away, with no reboot.

- Colima's VM is Ubuntu: "Colima uses Ubuntu as the underlying image"
  [verified: https://raw.githubusercontent.com/abiosoft/colima/main/docs/FAQ.md].
  A local Colima 0.10.3 VM reports `Ubuntu 24.04.4 LTS` on its serial console
  [verified locally].
- colima-core builds that image from the Ubuntu 24.04 *minimal* cloud image
  (`cloud-images.ubuntu.com/minimal/releases/noble/...`,
  `UBUNTU_VERSION="24.04"`) [verified:
  https://raw.githubusercontent.com/abiosoft/colima-core/main/scripts/cloud-image.sh,
  https://raw.githubusercontent.com/abiosoft/colima-core/main/dependencies.env].
- The minimal arm64 image installs `linux-image-6.8.0-*-generic` and
  `linux-modules-6.8.0-*-generic`, but **not** `linux-modules-extra` [verified:
  https://cloud-images.ubuntu.com/minimal/releases/noble/release/ubuntu-24.04-minimal-cloudimg-arm64.manifest].
- On noble arm64, `binder_linux.ko` is in `linux-modules-extra`
  (`/lib/modules/6.8.0-31-generic/kernel/drivers/android/binder_linux.ko.zst`)
  [verified: https://packages.ubuntu.com/noble/arm64/linux-modules-extra-6.8.0-31-generic/filelist].
  That listing is for 6.8.0-31; today's minimal image manifest carries a
  later 6.8.0 build. The module's location has not changed across noble
  updates as far as we know, but the package for the running kernel is
  checked only by the stage 0 commands [unverified for the exact kernel].
- So: `apt-get install linux-modules-extra-$(uname -r)` inside the VM, then
  `modprobe binder_linux devices=binder,hwbinder,vndbinder`. A module load
  should need no VM restart and no macOS reboot (a paper claim until stage 0).
  Whether Ubuntu builds
  `CONFIG_ANDROID_BINDERFS` into that module is [unverified]; it does not
  matter, because the `devices=` parameter creates the legacy device nodes
  redroid opens. One report of redroid failing when only binderfs was mapped
  to `/dev/binder` is a different setup (a hand-mapped binderfs directory)
  [verified: https://github.com/remote-android/redroid-doc/issues/859].
- vz or qemu: either. The kernel comes from the disk image, not the VM type.
  Colima defaults to `vz` [verified locally: `colima start --help` says
  `--vm-type ... (qemu, vz, krunkit) (default "vz")`]. Use `vz`, the same
  type the browser VM uses.
- A custom kernel is possible (`-i, --disk-image` with
  `--force-disk-image`) [verified locally], but the FAQ says overriding the
  image "is not supported" [verified: Colima FAQ]. Not needed.
- Page size: Ubuntu's arm64 `generic` kernel uses 4 KB pages, which redroid
  images expect [unverified for the exact build; check
  `getconf PAGESIZE` in stage 0].

arm64 is a plus here: most Android apps ship `arm64-v8a` code, so on an arm64
host they run natively with no translation layer.

### (b) The official Android emulator inside Colima

Needs `/dev/kvm` inside the Linux VM, which means nested virtualization.

- Colima has the switch: `-z, --nested-virtualization` [verified locally,
  Colima 0.10.3]. It needs `vmType: vz`, an M3 or newer chip and macOS 15 or
  newer [verified only through user reports:
  https://discuss.linuxcontainers.org/t/easy-way-to-try-incus-on-macos-with-colima/21153,
  https://gist.github.com/greut/1593b352d040a4a312982bcd8445cc70; Apple's own
  page for `VZGenericPlatformConfiguration.isNestedVirtualizationSupported`
  did not render, so the exact rule is unverified]. Turning it on for an
  existing VM means `colima stop` and `colima start -z`, which kills every
  browser session in that VM.
- The emulator must be a linux-aarch64 build. Google publishes emulator
  builds for Linux x86_64, macOS and Windows; an aarch64 Linux host build
  exists in Google's build system but we found no current official download
  or support statement [unverified;
  https://androidstudio.googleblog.com/2020/12/android-emulator-apple-silicon-preview.html,
  https://discussion.fedoraproject.org/t/android-studio-linux-arm-support-missing/105576].
- The pool hosts' chips are not recorded in this repo. Anything older than
  M3 cannot do this at all [unverified which Macs we have].

Rejected: it depends on an unsupported emulator build and on hardware we
have not confirmed, and it costs a full VM per phone inside a VM.

### (c) Cuttlefish

Google's virtual device for platform work. It needs `/dev/kvm` on the host,
and on arm64 the guide says to check for `/dev/kvm` [verified:
https://source.android.com/docs/devices/cuttlefish/get-started]. arm64 images
are `aosp_cf_arm64_only_phone` builds from ci.android.com, and the host
package must match the image build [verified: same page]. It has its own
WebRTC viewer.

Rejected for the same nested-virtualization dependency as (b), plus heavier
per-device cost (a crosvm VM each) and a viewer whose access model does not
match the desktop boxes.

### (d) The Android emulator natively on macOS, outside Colima

This is what Android Studio does, and probably what the local Android setup in progress uses.
It is the most compatible option: it is Google-supported, uses Apple's
Hypervisor framework, offers Google Play system images, and each phone is a
real VM.

What we give up compared with the container pool:

- **No container lease model.** `DockerRuntime` labels, `docker ps`-based
  reconcile and volume deletion do not apply. We would need a second runtime
  that spawns `emulator -avd ... -read-only -no-window -port N` processes and
  tracks PIDs and AVD directories on the macOS disk.
- **No cgroup caps.** Memory and CPU come from emulator flags, not a kernel
  limit, so a stuck phone can eat the host. Disk lives in the macOS user's
  home, outside the 40 GB VM disk cap.
- **Host exposure.** The emulator, its console, gRPC and adb all run as the
  macOS user on the pool host. A bug in the emulator's host process is a bug
  on the Mac itself, not in a throwaway Linux VM.
- **Watching.** The emulator has no VNC we can rely on; we would add a
  scrcpy viewer anyway.
- **Google Play images.** They come under the Android SDK license and need a
  Google account to be useful; we never bake one in (section 6).

Keep (d) as the fallback for one need redroid cannot meet: apps that require
Google Play services. Note that neither option passes Play Integrity,
because both are recognisable as emulators and redroid is rooted. If the real
goal is posting from creator apps, plan on real devices instead
(open question 1).

### Decision

**redroid in a dedicated `ocean-phones` Colima VM.**

| | (a) redroid | (b) emulator in Colima | (c) Cuttlefish | (d) emulator on macOS |
|---|---|---|---|---|
| Per-session isolation | container; VM is the real boundary (privileged) | VM in VM | VM in VM | VM per phone, on the host |
| RAM per phone | 3 GB cap (Android ~1.5–2.5 GB [unverified]) | 2–4 GB + VM | 2–4 GB + VM | 2–4 GB, no cap |
| Disk per phone | image layers shared; `/data` volume ~1–2 GB [unverified] | AVD copy | images per device | AVD in `~` |
| Cold start | container start + Android boot, target under 45 s [unverified] | 30–60 s+ [unverified] | similar to (b) | fast with snapshots |
| arm64 images | yes, Docker Hub | needs linux-aarch64 emulator | ci.android.com builds | yes |
| Licensing | Apache-2.0, AOSP | SDK license | AOSP | SDK license (Play images) |
| Needs nested virt | no | yes (M3+, macOS 15+) | yes | no |
| Host steps | one VM + one package | VM restart with `-z` | VM restart + host packages | Android SDK on macOS |

It fits the pool model we already have (one more Docker runtime), needs no
nested virtualization and no reboot, uses pullable Apache-2.0 images, and is
the cheapest per phone. Its weak point is isolation: see section 6.

## 3. How an agent drives a phone

### Actions

All agent actions go through the pool, not to adb directly:
`POST /sessions/{id}/phone` with `{"action": ..., ...}`. The pool runs
`docker exec <viewer> timeout --kill-after=2 <secs> adb -s 127.0.0.1:5555
<args>`. adbd's port is never published (a test fails if any run argv
publishes 5555), so the pool host cannot reach it. adbd is reachable only
from the phone's own per-session network, which only the phone and its
viewer share, and from the VM itself, where a shell already means docker and
root. The daemon needs no adb binary and no network path to the VM (the pool
is reached over Tailscale; #1978).

Built in `ops/phone-pool/phone_actions.py` (the closed allow-list: pure
`build_plan` and `parse_output`), `phone_runner.py` (`DockerExecRunner` and
`perform`) and `phone_session.py` (the session document). Each action becomes
exact `adb -s <serial> ...` argv steps:

| Action | Parameters | adb argv after `adb -s <serial>` | Result |
|---|---|---|---|
| `tap` | `x`, `y` (int, `0 <= x < width`, `0 <= y < height`) | `shell input tap X Y` | `null` |
| `swipe` | `x1`, `y1`, `x2`, `y2`; `duration_ms` (0–10000, default 300) | `shell input swipe X1 Y1 X2 Y2 MS` | `null` |
| `type` | `text` (1–1000 chars, no control chars) | ASCII: `shell input text '<chunk>'` per chunk. Other text: `shell settings get secure default_input_method` (must be ADBKeyBoard, else 409 `unicode_ime_inactive`), then `shell am broadcast -a ADB_INPUT_B64 --es msg <base64>` (must print `Broadcast completed`) | `null` |
| `key` | `key`: `home back enter recents power wakeup delete forward_delete tab space escape menu search up down left right volume_up volume_down` | `shell input keyevent KEYCODE_*` | `null` |
| `open_url` | `url` (`http`/`https`, printable ASCII, up to 2048) | `shell am start -a android.intent.action.VIEW -d '<url>'` | `null`; 422 `open_url_failed` when the output has an `Error` line or an `Exception` |
| `launch` | `package` (`com.example.app` form, up to 255) | `shell monkey -p <pkg> -c android.intent.category.LAUNCHER 1` | `null`; 422 `launch_failed` unless the output says `Events injected: 1` |
| `install_apk` | `path` (an `.apk` inside the pool's APK root, up to 512 MiB) | `exec-in cmd package install -r -t -S <size>`, with the file on stdin | `{installed: true}` only when the output starts with `Success`; otherwise 422 `install_failed` with the package manager's `INSTALL_FAILED_*` code. A missing path and a path outside the root both get 404 `apk_not_found`, so the endpoint does not reveal which host files exist |
| `list_packages` | `third_party` (bool, default false) | `shell pm list packages [-3]` | sorted package names |
| `screenshot` | none | `exec-out screencap -p` | PNG bytes (checked, up to 16 MiB) |
| `ui_dump` | none | `shell uiautomator dump /data/local/tmp/ocean-ui-<random>.xml` (must print `dumped to: <that path>`, else 502 `ui_dump_failed`), then `exec-out cat` of that file, then always `shell rm -f` it | UI hierarchy XML (up to 4 MiB) |
| `screen_size` | none | `shell wm size` | `{width, height}`, override size first |

Rules the code enforces, with tests:

- **The device shell.** `adb shell`, `exec-out` and `exec-in` join their
  arguments into one line for the phone's `sh`, so an argv list alone does
  not stop injection. Every device-side argument is a checked integer, a
  fixed table value, a safe token (`[A-Za-z0-9_.,:/=+@%-]+`) or exactly one
  `shlex.quote`d word. `_device` refuses anything else before it can run.
  Tests parse each step the way the phone's shell will and check that
  injection attempts arrive as one literal word.
- **Bounds come from the device.** `tap` and `swipe` check against the size
  the phone reported (`screen_size`, override size first), not the size
  requested at boot. The pool reads it once after boot and keeps it on the
  lease. Booleans are not numbers.
- **`input text` escaping.** AOSP's `InputShellCommand.sendText` turns every
  `%s` into a space and has no escape for a literal `%s`. So spaces are sent
  as `%s`, a literal `%` followed by `s` is split across two calls (each call
  starts a fresh escape state), and text is chunked at 200 characters. The
  test simulates the AOSP escape pass on every chunk.
- **Unicode.** `input text` cannot type characters outside the virtual
  keyboard's key map. `sendText` passes the text to
  `KeyCharacterMap.getEvents` and does not handle its null result [verified
  in AOSP `services/core/java/com/android/server/input/InputShellCommand.java`].
  The standard workaround is the ADBKeyBoard input method (GPL-2.0;
  `am broadcast -a ADB_INPUT_B64 --es msg <base64>`; IME
  `com.android.adbkeyboard/.AdbIME`) [verified:
  https://github.com/senzhk/ADBKeyBoard]. `type` uses it only when the
  lease records that IME as active (`Device.unicode_ime`); otherwise
  non-ASCII text is refused with 400 `unicode_needs_ime`. Base64 keeps the
  device-shell argument inside the safe alphabet. Installing and selecting
  the IME per phone is stage 4. We do not bake it into any image.
- **APK install.** The path is resolved like `resolve_seed` (symlinks and
  `..` first, then it must be inside the APK root), must be a regular `.apk`
  file and is size-checked. It is streamed over `docker exec --interactive`
  stdin into `cmd package install -S <size>`, so no copy lands anywhere.
  `docker cp` cannot write into the viewer's tmpfs `/tmp` [verified:
  https://docs.docker.com/reference/cli/docker/container/cp/]. Streaming
  `cmd package install -S` from stdin is how adb's own installer works
  [verified: AOSP `adb/client/adb_install.cpp`]. The `adb exec-in` spelling
  must be confirmed on the device in stage 1 [unverified]. `-t` allows our
  own test builds.
- **Exit 0 is not success.** `am start`, `am broadcast`, `monkey` and
  `uiautomator dump` can exit 0 after failing. Each step has a named check
  on its own output (`ActionPlan.checks`). A failure is an error with a
  fixed message, never `ok`, and device text is never copied into it.
- **No stale UI dumps.** Each `ui_dump` uses a fresh random file, so a
  failed dump cannot return an older screen, and two concurrent dumps on one
  phone cannot collide. The step-1 check proves the dump happened, and a
  cleanup step deletes the file even after a failure. With a unique name,
  an `rm -f` before the dump would add a round trip and catch nothing.
- **Bounds on every run.** Coreutils `timeout` kills adb inside the
  container (15 s for input, 30 s for captures, 300 s for installs), and a
  host timer kills `docker exec` 5 s later. The limits are per step, so a
  two-step `ui_dump` can take up to 2 × 30 s plus 2 × 5 s. The host kill
  reaches only the direct child, so the runner's command must be the docker
  binary itself, never a wrapper script. stdout is read up to the cap plus
  one byte and the process is killed beyond it. stderr is discarded, so
  device and Docker text never reach an error message. Errors: 504
  `action_timeout`, 502 `output_too_large` / `action_failed` / `bad_output`,
  503 `runtime_unavailable`.
- `launch` succeeds only on `Events injected: 1`, whatever `monkey`'s exit
  code is [the exact output wording is unverified on redroid; stage 1].

Known limits: no audio, camera, GPS, SMS or telephony. Software GPU
rendering, so heavy 3D apps will be slow.

### Watching and taking over

Smallest stack that matches the desktop boxes: a **viewer sidecar** per
phone, built like the browser image.

```text
phone container (redroid, privileged)  <-- shares network namespace -->  viewer container (unprivileged)
  adbd 127.0.0.1:5555                                                      adb client + server
                                                                           scrcpy (window on Xvfb)
                                                                           x11vnc 127.0.0.1:5900
                                                                           websockify/noVNC 0.0.0.0:6080
published by the phone container: 127.0.0.1::6080 only (adbd's 5555 is never published)
```

- scrcpy (Apache-2.0) streams the screen and injects mouse and keyboard input
  as touches and keys [verified options: `--serial`, `--no-audio`,
  `--window-borderless`, `--window-x/-y/-width/-height`, `--max-fps`,
  `--video-bit-rate`, `--render-driver software`, `--no-clipboard-autosync`;
  `SCRCPY_SERVER_PATH` env;
  https://raw.githubusercontent.com/Genymobile/scrcpy/master/app/scrcpy.1].
- The operator sees the phone through the **same** x11vnc + noVNC path as a
  desktop box, so the Surface grid and takeover code need only a `kind`
  field and a portrait tile.
- Rejected: ws-scrcpy (MIT, Node server, needs H.264 MSE in the browser,
  its own UI and no view-only mode)
  [https://awesome.ecosyste.ms/projects/github.com%2FNetrisTV%2Fws-scrcpy];
  redroid has no built-in VNC.

Packaging facts:

- scrcpy is not in Debian bookworm or trixie main. It is in
  `trixie-backports` (contrib) as `3.3.4-1~bpo13+1` for arm64
  [verified: https://packages.debian.org/search?keywords=scrcpy].
- The Debian package ships only the client. "Server (mobile) binary will be
  downloaded directly from upstream" [verified:
  https://packages.debian.org/trixie-backports/scrcpy]. The viewer image
  downloads `scrcpy-server-v3.3.4` from the upstream release and checks a
  SHA-256 build argument. The asset name and hash must be confirmed on the
  release page at build time [unverified].
- `adb` (`1:34.0.5-12`) is in trixie main for arm64 [verified:
  https://packages.debian.org/trixie/adb].

### Takeover semantics (same as desktop boxes)

- **View-only is enforced by the server, not the client.** x11vnc reads a
  password file where lines after `__BEGIN_VIEWONLY__` are view-only
  passwords [verified:
  https://raw.githubusercontent.com/LibVNC/x11vnc/master/doc/OPTIONS.md].
  `vnc_view_url` carries the view password; `vnc_url` carries the control
  password. A view-only client cannot send input, even with a modified noVNC.
  The desktop boxes should adopt the same scheme (today the browser image has
  one password, so view-only depends on noVNC's `view_only=1`).
- **One controller at a time.** The daemon keeps one operator-control lock
  per box, keyed by `(kind, session_id)`, the same lock the desktop boxes
  use. While the operator holds it, agent phone actions that change state
  (`phone_actions.MUTATING`: `tap`, `swipe`, `type`, `key`, `open_url`,
  `launch`, `install_apk`) fail with
  `phone_operator_control: the operator has control of this phone`, which
  mirrors `browser_operator_control:`. Read actions (`READ_ONLY`:
  `screenshot`, `ui_dump`, `list_packages`, `screen_size`) keep working so
  the agent can see what the operator did.
  Releasing the lock hands control back. The lock lives in the daemon,
  not the pool, so the pool stays stateless about who is driving.
- The control URL is shown only to the operator who takes the lock. Grid
  tiles use the view URL.

## 4. Pool contract delta

Backwards compatible: `kind` defaults to `"desktop"`, and every existing
field and status code keeps its meaning.

```text
POST /sessions
  {session_id, kind?: "desktop" | "phone", seed_profile?, headful?}
  desktop (default): 201 {cdp_ws_url, vnc_url, vnc_view_url, expires_at}   # unchanged
  phone:             201 {kind: "phone", session_id, vnc_url, vnc_view_url, expires_at,
                          screen: {width, height, dpi},
                          actions_url: "/sessions/{id}/phone", actions: [...]}
  unknown kind       -> 400 invalid_kind
  phone + seed_profile -> 400 seed_unsupported
  phone pool not configured or binder missing -> 503 phone_unavailable

DELETE /sessions/{id}?kind=phone          (kind defaults to desktop)
POST   /sessions/{id}/renew?kind=phone
POST   /sessions/{id}/phone  {action, ...} -> 200 JSON, or image/png for screenshot
                             -> 404 when the session holds no phone; 400 for bad parameters
GET    /sessions          -> each item gains "kind"; old clients ignore it
GET    /health            -> gains "phone": {status, sessions, max_sessions}
```

Implementation: a second `PoolService` built with `PhoneRuntime`, so phone
leases have their own table, cap and TTL. The same `session_id` can hold one
desktop and one phone. The HTTP layer (#2047, pool-http lane) picks the
service by `kind`. `PoolService` itself does not change: `PhoneRuntime`
provides the same `create` / `remove` / `list_containers` / `disk_free_gb`
duck type.

The phone document is built by the pure `phone_session_document` in
`ops/phone-pool/phone_session.py`, shaped like the browser pool's
`session_document`. The noVNC passwords go in the URL fragment,
`view_only` is explicit, and `resize=scale` fits the portrait screen into a
tile. Through the session gateway, the links use the prefix
`p/<session>/<capability>/vnc/`, not the desktop's `b/...`, so one
`session_id` can hold a desktop and a phone. The gateway must route `p/`
to the phone's noVNC port. adbd's port is never published. The tests check
the run argv for that, and check that no port, serial or "adb" appears in
the document.

VNC secrets use the browser pool's scheme (pool-http lane): two distinct
random 8-character alphanumeric passwords (`new_vnc_passwords`), written as an
x11vnc password file (`vnc_passfile`: control, `__BEGIN_VIEWONLY__`, view)
over `docker exec --interactive` stdin to `/tmp/ocean-vnc-secrets` in the
viewer's tmpfs. The viewer's environment names only that path
(`OCEAN_PHONE_VNC_SECRETS`). The entrypoint waits for a regular file it
owns, moves it into its runtime directory, and x11vnc reads it with
`-passwdfile rm:`, which deletes it. Secrets never appear in argv, the
environment, `docker inspect` or the logs, and the entrypoint has no
fallback that generates or prints one. `PhoneRuntime.create(...,
vnc_passwords=None)` takes the pool's pair when the merged `PoolService`
passes one, and generates its own with today's. The pair rides on the
`PhoneContainer` (hidden from `repr`) to `phone_session_document`. The
viewer has no Docker restart policy, because a restart empties tmpfs and
loses the secrets. The entrypoint restarts scrcpy itself instead, and gives
up after 5 quick failures in a row, so the container exits and the pool
reaps it.

Daemon side (Rust, stage 3): `[phone] enabled = true` uses the same
`pool_url` and token as `[browser]`; `phone_*` tools are registered only
when `/health` reports a phone pool. `GET /v1/browser/boxes` items gain
`kind`.

## 5. Resource caps

| | RAM cap | CPU | Notes |
|---|---|---|---|
| Desktop box (today) | 2 GB | 1.5 | issue #1979 |
| Phone container | 3 GB (`--memory 3g --memory-swap 3g`) | 2 | software rendering is CPU-heavy |
| Phone viewer | 512 MB | 0.5 | Xvfb + scrcpy decode + x11vnc |
| **Per phone session** | **3.5 GB** | **2.5** | |

Recommended `ocean-phones` VM: `--memory 16 --cpu 8 --disk 40`, with
`max_sessions = 4` for phones (4 × 3.5 GB = 14 GB, leaving about 2 GB for
the VM). The redroid image is about 2 GB unpacked and shared [unverified];
each phone's `/data` volume grows by about 1–2 GB [unverified]. Stage 1
measures both and sets the real cap.

Why not share the #1979 browser VM (48 GB / 12 CPU / 40 GB)? 20 desktops
already cap at 40 GB of RAM; four phones would push the caps to 54 GB, more
than the VM has. Phones also need `--privileged` (section 6), and keeping
them out of the VM that renders arbitrary web pages limits what one breakout
reaches. If the Studio cannot spare 16 GB more, the operator can instead
lower the browser cap to 16 sessions and run phones in the same VM. That
needs the binder package in that VM and `--mount none`.

The disk floor (`min_free_gb`) uses `DockerRuntime.disk_free_gb`, which
measures the macOS disk that holds the VM image, not the VM's own 40 GB
disk. That is a gap in the browser pool too (section 9).

## 6. Security

- **adb is unauthenticated** and allows `adb root`. adbd listens on port
  5555 inside the phone's network namespace and is **never published**. No
  process on the pool Mac can reach it. Agents reach it only through the
  pool's bearer-authenticated, allow-listed actions, which run over
  `docker exec`. Each phone gets its own Docker network
  (`ocean-phone-net-<id>`), never the default bridge, so other phones and
  browser boxes cannot reach its adbd or noVNC. The VM can still route to
  the bridge, but a VM shell already has docker, and so root.
- **The phone is one trust domain.** Apps on the phone can reach their own
  adbd on localhost, and redroid builds allow `adb root`. Treat anything that
  runs on the phone as able to become root in the phone.
- **`--privileged` makes the VM the real boundary.** Root in a privileged
  container is root in the VM. So: a dedicated `ocean-phones` VM;
  `--mount none` (Colima mounts the user's home by default, and a privileged
  breakout would reach it); no credentials, tokens or SSH keys in the VM; no
  host mounts in any container (profiles and data are named volumes). A phone
  breakout can reach other phones in the same VM, but not browsers and not
  the Mac. If agents will install untrusted APKs, either stage 4 removes
  `--privileged` (narrow capabilities plus `--device` for the binder nodes;
  [unverified] whether redroid boots that way) or we move to one VM per phone.
- **The viewer is unprivileged:** `--cap-drop ALL`,
  `--security-opt no-new-privileges`, non-root user, `/tmp` on tmpfs, VNC
  passwords and adb keys under `/tmp` only.
- **No Google accounts are ever baked in.** Images are stock AOSP with no
  GApps. No account, cookie or token is copied into an image or volume.
  Signing a phone into any account is a per-session operator action. The
  phone and its data are deleted at the end of the lease.
- **Input checks.** Actions accept only integers in range, fixed key names,
  `http`/`https` URLs and printable ASCII text, with shell quoting
  (section 3).

## 7. Staged plan with acceptance tests

**Stage 0: operator, one time** (section 8). This is the first acceptance
step. Until it passes, the binder, kernel and no-reboot claims above are
claims about package lists and docs, not about a running Colima VM. Accept
when all of these, run on the real VM, print what is shown:

```bash
colima ssh --profile ocean-phones -- uname -r                     # e.g. 6.8.0-NNN-generic
colima ssh --profile ocean-phones -- sh -c 'dpkg -s "linux-modules-extra-$(uname -r)" | grep Status'
                                                                  # Status: install ok installed
colima ssh --profile ocean-phones -- sudo modprobe binder_linux devices=binder,hwbinder,vndbinder && echo loaded
colima ssh --profile ocean-phones -- ls -l /dev/binder /dev/hwbinder /dev/vndbinder
                                                                  # three character devices (c...)
colima ssh --profile ocean-phones -- getconf PAGESIZE              # 4096
colima ssh --profile ocean-phones -- cat /proc/filesystems | grep -E 'binder|tmpfs'
docker --context colima-ocean-phones images                       # pinned redroid tag and ocean-phone-viewer
```

Record each output in the events file with the date. If `getconf PAGESIZE`
is not 4096 or the binder devices are missing, stop: the redroid option
does not hold on that host as built.

**Stage 1: runtime, actions and image** (offline part BUILT on
`ec/ocean-vm-phone-box`: `PhoneRuntime`, `phone_actions`, `phone_runner`,
`phone_session`, the viewer `Dockerfile` and `entrypoint.sh`, 68 offline
tests, after the independent review's fixes). Still to do: a labelled smoke
run on the phone VM:

1. `create("smoke")` returns within 90 s, and the viewer logs
   `phone-viewer: ready`. Record the real boot time.
2. `perform(..., "screen_size")` returns 720×1280. `screenshot` returns a
   PNG of that size.
3. `tap` on the launcher's app drawer changes the next screenshot.
4. `type` with `a b'c;reboot 100%sure` produces exactly that text in a
   focused field, and the phone does not reboot.
5. `install_apk` with a small test APK through `exec-in` gives
   `{installed: true}`; `launch` opens it; `list_packages third_party=true`
   lists it.
6. `ui_dump` returns XML that starts with `<?xml`.
7. `launch` of a missing package fails (see the monkey note in section 3).
8. noVNC with the control password moves the phone. noVNC with the view
   password shows the screen but taps do nothing.
9. `remove()` leaves no container, volume or network with the session
   label (`docker ps -a`, `docker volume ls`, `docker network ls`).
10. Record `docker stats` RAM after boot and the size of the `/data` volume;
    update the caps in section 5.

**Stage 2: pool HTTP** (after #2047 lands). `kind` on `POST /sessions`,
`DELETE`, `renew` and `GET /sessions`; `POST /sessions/{id}/phone`;
`/health.phone`. Fake-runtime HTTP tests: every route rejects missing or
wrong tokens, an unknown kind gets 400, phone with a seed gets 400, a bad
action gets 400, desktop responses are unchanged byte for byte, and one
`session_id` can hold one desktop and one phone. Binder preflight at startup
that **self-heals**: if `/dev/binder` is missing in the VM, the pool runs the
idempotent stage 0 module command (`colima ssh` with `modprobe`), checks
again, and only then reports `phone_unavailable`. Wiring, on top of the
pool lane's `PoolService` changes: after `PhoneRuntime.create`, the pool
calls `perform(..., "screen_size")` once and keeps a `phone_actions.Device`
(serial, reported size, `--apk-root`, `unicode_ime`) on the lease. The
`/phone` handler calls `phone_runner.perform(runner, viewer_id, device,
action, params)` and returns `image/png` for `screenshot`, otherwise JSON
`{"result": ...}`. `PoolError` status and code pass through unchanged.

**Stage 3: daemon tools** (Rust, `ocean-runtime` tools; contract below).
Mock-pool tests: each tool sends the documented body; tools that change the
phone return `phone_operator_control:` while the lock is held and read tools
still work; pool down gives `phone_host_unavailable:`; a pool 4xx gives
`phone_invalid_request:`; the tool list is empty when the pool reports no
phone support.

Rust `phone_*` tool contract. One tool per pool action. The daemon leases a
phone on the first `phone_*` call of a session (`POST /sessions` with
`kind: "phone"`), renews it while the session is active, and releases it at
session end, exactly like the remote browser backend (#1978). Every tool
calls `POST {pool_url}/sessions/{session_id}/phone` with
`{"action": <name>, ...params}` and the pool bearer token.

| Tool | JSON schema (`type: object`, `additionalProperties: false`) | Returns | Changes phone |
|---|---|---|---|
| `phone_tap` | `x`, `y`: integer ≥ 0 (required) | `"ok"` | yes |
| `phone_swipe` | `x1`, `y1`, `x2`, `y2`: integer ≥ 0 (required); `duration_ms`: integer 0–10000 | `"ok"` | yes |
| `phone_type` | `text`: string, 1–1000 (required) | `"ok"` | yes |
| `phone_key` | `key`: enum of the 19 key names in section 3 (required) | `"ok"` | yes |
| `phone_open_url` | `url`: string, `^https?://`, up to 2048 (required) | `"ok"` | yes |
| `phone_launch` | `package`: string matching `^[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z][A-Za-z0-9_]*)+$` (required) | `"ok"` | yes |
| `phone_install_apk` | `path`: string, a file under the pool's APK root (required) | `{"installed": true}` | yes |
| `phone_list_packages` | `third_party`: boolean | `{"packages": [...]}` | no |
| `phone_screenshot` | none | an image content block (PNG, or JPEG when the PNG is too big) | no |
| `phone_ui_dump` | none | UI XML as text (already capped at 4 MiB by the pool; the tool may trim further for context) | no |
| `phone_screen_size` | none | `{"width", "height"}` | no |

Error prefixes (the first word of the tool error, mirroring the browser
tools):

- `phone_operator_control:` the operator holds this box's control lock
  (`(kind="phone", session_id)`); only the "changes phone" tools are refused.
- `phone_host_unavailable:` the pool is unreachable, has no phone support
  (503 `phone_unavailable`, `runtime_unavailable`), or the lease could not be
  made. Mirrors `browser_host_unavailable:`. There is no fallback to a local
  device.
- `phone_busy:` the phone pool is at capacity (429 `capacity_reached`).
  Mirrors `browser_busy:`.
- `phone_invalid_request:` the pool answered 400, 404, 409 or 413 (bad
  coordinates, unknown key, `unicode_needs_ime`, `unicode_ime_inactive`,
  `apk_not_found` for a missing APK or one outside the root, and so on). The pool's `code` follows the prefix, for example
  `phone_invalid_request: unicode_needs_ime`.
- `phone_action_failed:` the pool answered 422 (`install_failed` with the
  `INSTALL_FAILED_*` code, `open_url_failed`, `launch_failed`), 502 or 504
  (`action_failed`, `bad_output`, `ui_dump_failed`, `output_too_large`,
  `action_timeout`).

Rust must not re-validate more strictly than the pool, since the pool owns
the allow-list. Schemas only help the model build a valid call.
`/v1/browser/boxes` items gain `kind`. The Surface grid shows phone tiles
in portrait.

**Stage 4: polish.** Portrait phone tiles in the Surface grid. Install and
select ADBKeyBoard per phone (an operator-provided APK from the APK root; it
sets `unicode_ime` on the lease), so non-ASCII text works. APK upload over
HTTP for daemons that cannot write to the APK root. A test of removing
`--privileged`.

## 8. One-time host steps (operator)

No macOS reboot is needed. No nested virtualization is needed. The steps
create a new VM and leave the browser VM alone. On the Studio, get the OK
from the "Max out Studio local model speed" thread first (#1979 note).

```bash
# 1. A dedicated VM with no host mounts.
colima start --profile ocean-phones --vm-type vz --arch aarch64 \
  --cpus 8 --memory 16 --disk 40 --mount none --runtime docker

# 2. Binder for redroid, loaded now and on every VM boot. No restart needed.
colima ssh --profile ocean-phones -- sudo sh -c '
  apt-get update &&
  apt-get install -y "linux-modules-extra-$(uname -r)" &&
  echo binder_linux > /etc/modules-load.d/ocean-phone.conf &&
  echo "options binder_linux devices=binder,hwbinder,vndbinder" > /etc/modprobe.d/ocean-phone.conf &&
  modprobe binder_linux devices=binder,hwbinder,vndbinder &&
  ls -l /dev/binder /dev/hwbinder /dev/vndbinder'

# 3. Images: the pinned redroid tag and the viewer.
docker --context colima-ocean-phones pull redroid/redroid:14.0.0_64only-240527
docker --context colima-ocean-phones build -t ocean-phone-viewer:latest \
  --build-arg SCRCPY_SERVER_SHA256=<sha256 from the scrcpy v3.3.4 release page> \
  platform/ocean-os/ops/phone-pool
```

If the VM's kernel is later upgraded, the `linux-modules-extra` package for
the new kernel must be installed too. The stage 2 preflight does that by
itself.

## 9. Findings in the browser pool (outside this lane)

Found while reading `ops/browser-pool/` at 4e1d490e:

1. `DockerRuntime.run_args` passes no `--tmpfs /tmp`, but `entrypoint.sh`
   exits 1 unless `/tmp` is tmpfs. Every pool-launched browser would stop at
   start.
2. `run_args` passes no `--network`, but `ops/README.md` says each session
   "must run on its own user-defined network ... never the default bridge".
3. `run_args` sets `OCEAN_BROWSER_PROFILE` and `OCEAN_BROWSER_HEADLESS`, but
   `entrypoint.sh` reads neither: seed profiles are never used, and the
   browser is always headful.
4. `disk_free_gb` measures the macOS disk, not the VM's 40 GB disk.

`PhoneRuntime` avoids 1 and 2 for phones. The browser pool needs its own fix.

## 10. Open questions

1. What will agents do on the phone? Web and AOSP apps work. Apps that need
   Google Play services do not, and none of these options pass Play
   Integrity. Creator-app posting probably needs real devices.
2. Which Macs are the pool hosts (chip, RAM)? This decides whether 16 GB for
   phones is available, and whether nested virtualization would ever be an
   option.
3. Does the pool-installer lane create VMs with `--mount none`? It should, for
   both VMs.
4. What is the local Android setup in progress ("needs your OK and a reboot")? If it
   is the macOS emulator, it is option (d) and complements this design. It is
   not a pooled replacement.
