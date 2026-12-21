# Ocean VM phone box: a disposable Android phone per agent session

Status: design proposal with an offline-tested prototype (`ops/phone-pool/`).
Nothing here has been run against a real VM, image or device yet.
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

Evidence key: **[verified]** means checked in a source or on a local machine
in this session; **[unverified]** means a claim we could not check and that
stage 1 must measure.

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
- So: `apt-get install linux-modules-extra-$(uname -r)` inside the VM, then
  `modprobe binder_linux devices=binder,hwbinder,vndbinder`. A module load
  needs no VM restart and no macOS reboot. Whether Ubuntu builds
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
`docker exec <viewer> adb -s 127.0.0.1:5555 <args>`. adbd never leaves the
phone's network namespace, and the daemon needs no adb binary and no network
path to the VM (the pool is reached over Tailscale; #1978).

| Action | Parameters | adb command |
|---|---|---|
| `tap` | `x`, `y` | `shell input tap X Y` |
| `swipe` | `x1`, `y1`, `x2`, `y2`, `duration_ms` | `shell input swipe X1 Y1 X2 Y2 MS` |
| `type` | `text` (printable ASCII, up to 500 chars) | `shell input text '<quoted>'` |
| `key` | `key` (`home`, `back`, `enter`, `recents`, `power`, `delete`, `tab`, `escape`, `menu`, `search`) | `shell input keyevent KEYCODE_*` |
| `open_url` | `url` (`http`/`https` only) | `shell am start -a android.intent.action.VIEW -d '<quoted>'` |
| `screenshot` | none | `exec-out screencap -p` (PNG bytes) |
| `ui_tree` | none | `exec-out uiautomator dump /dev/tty` (XML) [unverified on redroid] |
| `install_apk` | upload | stage 4: `docker cp` into the viewer, then `adb install -r` |

`adb shell` joins its arguments into one command line for the device's
shell, so every argument is either a checked integer, a value from a fixed
table, or a single-quoted string (`shlex.quote`). This is the one place where
untrusted text meets a shell, and the prototype tests it.

Known limits in v1: `input text` is ASCII only and turns spaces into `%s`
(Unicode needs an input-method app; stage 4). No audio, camera, GPS, SMS or
telephony. Software GPU rendering, so heavy 3D apps will be slow.

### Watching and taking over

Smallest stack that matches the desktop boxes: a **viewer sidecar** per
phone, built like the browser image.

```text
phone container (redroid, privileged)  <-- shares network namespace -->  viewer container (unprivileged)
  adbd 127.0.0.1:5555                                                      adb client + server
                                                                           scrcpy (window on Xvfb)
                                                                           x11vnc 127.0.0.1:5900
                                                                           websockify/noVNC 0.0.0.0:6080
published by the phone container: 127.0.0.1::5555 (debug only) and 127.0.0.1::6080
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
  (`tap`, `swipe`, `type`, `key`, `open_url`, `install_apk`) fail with
  `phone_operator_control: the operator has control of this phone`, which
  mirrors `browser_operator_control:`. Read actions (`screenshot`,
  `ui_tree`) keep working so the agent can see what the operator did.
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
  phone:             201 {kind: "phone", vnc_url, vnc_view_url, expires_at,
                          screen: {width, height, dpi}, android: "14",
                          actions_url: "/sessions/{id}/phone"}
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

The adb endpoint (`127.0.0.1:<port>` on the pool host) is published only for
debugging on the pool host and is not returned to callers.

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

- **adb is unauthenticated.** adbd listens on port 5555 inside the phone's
  network namespace. It is published only to `127.0.0.1` on the pool host,
  and agents reach it only through the pool's bearer-authenticated,
  allow-listed actions. Each phone gets its own Docker network
  (`ocean-phone-net-<id>`), never the default bridge, so other phones and
  browser boxes cannot reach its adbd or noVNC.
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

**Stage 0: operator, one time** (section 8). Accept when, inside the VM,
`ls -l /dev/binder /dev/hwbinder /dev/vndbinder` shows character devices,
and `docker --context colima-ocean-phones images` lists the pinned redroid
image and `ocean-phone-viewer`.

**Stage 1: runtime and image** (this branch: offline part). `PhoneRuntime`,
the viewer `Dockerfile` and `entrypoint.sh`, and argv tests. Then a labelled
smoke run on the phone VM:

1. `create("smoke")` returns within 90 s, and the viewer logs
   `phone-viewer: ready`. Record the real boot time.
2. The `screenshot` action returns a PNG of 720×1280.
3. `tap` on the launcher's app drawer changes the next screenshot.
4. `type` with `a b'c;reboot` produces the literal text in a focused field,
   and the phone does not reboot.
5. noVNC with the control password moves the phone. noVNC with the view
   password shows the screen but taps do nothing.
6. `remove()` leaves no container, volume or network with the session
   label (`docker ps -a`, `docker volume ls`, `docker network ls`).
7. Record `docker stats` RAM after boot and the size of the `/data` volume;
   update the caps in section 5.

**Stage 2: pool HTTP** (after #2047 lands). `kind` on `POST /sessions`,
`DELETE`, `renew` and `GET /sessions`; `POST /sessions/{id}/phone`;
`/health.phone`. Fake-runtime HTTP tests: every route rejects missing or
wrong tokens, an unknown kind gets 400, phone with a seed gets 400, a bad
action gets 400, desktop responses are unchanged byte for byte, and one
`session_id` can hold one desktop and one phone. Binder preflight at startup
that **self-heals**: if `/dev/binder` is missing in the VM, the pool runs the
idempotent stage 0 module command (`colima ssh` with `modprobe`), checks
again, and only then reports `phone_unavailable`.

**Stage 3: daemon tools** (Rust, `ocean-runtime` tools). `phone_tap`,
`phone_swipe`, `phone_type`, `phone_key`, `phone_open_url`,
`phone_screenshot`, `phone_ui_tree` as an HTTP client of the pool; the
operator-control lock with `phone_operator_control:`; `kind` in
`/v1/browser/boxes`. Mock-pool tests: tools return the documented error while
the lock is held, and reads still work.

**Stage 4: polish.** Portrait phone tiles in the Surface grid, APK install
by upload, Unicode text, and a test of removing `--privileged`.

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
