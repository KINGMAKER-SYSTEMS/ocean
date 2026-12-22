#!/usr/bin/env bash
# Starts the browser-pool computer: Xvfb, openbox, x11vnc (localhost only),
# noVNC on 6080, and headful Chromium with CDP on 9222. Waits until readiness
# is proven, then waits until any child exits. Tears the rest down and removes
# the temporary profile on every exit path, once.
set -euo pipefail

DISPLAY_VALUE="${DISPLAY:-:0}"
SCREEN="${BROWSER_SCREEN:-1280x800x24}"
VNC_PORT=5900
NOVNC_PORT=6080
CDP_PORT=9222
NOVNC_WEB=/usr/share/novnc
SCREEN_DIR=/tmp/ocean-screen

# Profile and VNC secrets must never reach the container's writable overlay.
# Refuse to start unless /tmp is a tmpfs mount (run with --tmpfs /tmp).
if ! awk '$2 == "/tmp" && $3 == "tmpfs" { found = 1 } END { exit !found }' /proc/mounts; then
  echo "browser-pool: /tmp must be a tmpfs mount (run with --tmpfs /tmp)" >&2
  exit 1
fi

RUNTIME_DIR="$(mktemp -d /tmp/browser-pool.XXXXXX)"
PROFILE_DIR="${RUNTIME_DIR}/profile"
VNC_PASSFILE="${RUNTIME_DIR}/vnc.passwd"
mkdir -p "${PROFILE_DIR}"

PIDS=()

cleanup() {
  trap - EXIT
  local pid
  for pid in "${PIDS[@]}"; do
    kill "${pid}" 2>/dev/null || true
  done
  for pid in "${PIDS[@]}"; do
    wait "${pid}" 2>/dev/null || true
  done
  rm -rf "${RUNTIME_DIR}" "${SCREEN_DIR}"
}
# Signals only request an exit; the EXIT trap performs the single cleanup.
on_signal() {
  exit 0
}
trap cleanup EXIT
trap on_signal INT TERM

start() {
  "$@" &
  PIDS+=("$!")
}

wait_for_socket() {
  local socket="$1" attempt
  for attempt in $(seq 1 100); do
    [[ -S "${socket}" ]] && return 0
    sleep 0.1
  done
  echo "browser-pool: timed out waiting for ${socket}" >&2
  return 1
}

# Succeeds once the URL answers with an HTTP 2xx within the bounded retries.
# The opener ignores HTTP(S)_PROXY so container-local probes never leave the
# container, even on hosts that inject a proxy.
wait_for_http() {
  local url="$1" name="$2" attempt
  for attempt in $(seq 1 300); do
    if python3 -c '
import sys, urllib.request
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
try:
    opener.open(sys.argv[1], timeout=2).read(1)
except Exception:
    sys.exit(1)
' "${url}" >/dev/null 2>&1; then
      return 0
    fi
    sleep 0.1
  done
  echo "browser-pool: ${name} never became ready at ${url}" >&2
  return 1
}

# Succeeds once x11vnc answers with an RFB protocol banner on loopback.
wait_for_rfb() {
  local port="$1" attempt
  for attempt in $(seq 1 300); do
    if python3 -c '
import socket, sys
try:
    with socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=2) as sock:
        banner = sock.recv(12)
except OSError:
    sys.exit(1)
sys.exit(0 if banner.startswith(b"RFB ") else 1)
' "${port}" >/dev/null 2>&1; then
      return 0
    fi
    sleep 0.1
  done
  echo "browser-pool: VNC backend never answered RFB on 127.0.0.1:${port}" >&2
  return 1
}

# Succeeds once a regular file owned by this user exists at the path, within
# the bounded retries.
wait_for_owned_file() {
  local path="$1" attempt
  for attempt in $(seq 1 300); do
    [[ -f "${path}" && ! -L "${path}" && -O "${path}" ]] && return 0
    sleep 0.1
  done
  echo "browser-pool: timed out waiting for ${path}" >&2
  return 1
}

# Fails if any started child has already exited.
require_children_running() {
  local pid
  for pid in "${PIDS[@]}"; do
    if ! kill -0 "${pid}" 2>/dev/null; then
      echo "browser-pool: a required child process exited before ready" >&2
      return 1
    fi
  done
}

# Every computer is headful on Xvfb so the operator can always watch it and
# take over; there is no headless mode. Refuse a request for one rather than
# silently ignoring it.
case "${OCEAN_BROWSER_HEADLESS:-0}" in
  0 | false | "") ;;
  *)
    echo "browser-pool: OCEAN_BROWSER_HEADLESS=${OCEAN_BROWSER_HEADLESS} is not supported; this computer is always headful so it can be watched" >&2
    exit 1
    ;;
esac

# Seed profile: OCEAN_BROWSER_PROFILE names a directory (the pool mounts the
# session's copied seed read-only at /profile). Copy it into the tmpfs profile;
# Chromium never uses it in place. Drop the singleton locks a seed carries from
# the browser that made it, or Chromium would treat the profile as in use.
if [[ -n "${OCEAN_BROWSER_PROFILE:-}" ]]; then
  if [[ ! -d "${OCEAN_BROWSER_PROFILE}" ]]; then
    echo "browser-pool: OCEAN_BROWSER_PROFILE is not a directory" >&2
    exit 1
  fi
  cp -R --no-dereference --preserve=mode,timestamps "${OCEAN_BROWSER_PROFILE}/." "${PROFILE_DIR}/"
  rm -f "${PROFILE_DIR}"/Singleton{Lock,Socket,Cookie}
fi

# -fbdir keeps the live screen as an XWD file (Xvfb_screen0) on the tmpfs. The
# pool reads it for desktop screenshots (ops/browser-pool/desktop_actions.py),
# so the image carries no screenshot tool. The path is fixed: the pool names it.
mkdir -p -m 0700 "${SCREEN_DIR}"
start Xvfb "${DISPLAY_VALUE}" -screen 0 "${SCREEN}" -nolisten tcp -ac +extension RANDR -fbdir "${SCREEN_DIR}"
wait_for_socket "/tmp/.X11-unix/X${DISPLAY_VALUE#:}"

DISPLAY="${DISPLAY_VALUE}" start openbox --sm-disable

# VNC passwords. Under the pool, OCEAN_BROWSER_VNC_SECRETS names (it never
# holds) a tmpfs path that the pool fills over `docker exec` stdin with an
# x11vnc password file: the control password, then __BEGIN_VIEWONLY__ and the
# view-only password. The secrets never appear in the environment, argv,
# `docker inspect` or the writable overlay, and x11vnc deletes the file once
# read (rm:). Standalone: VNC_PASSWORD when provided, otherwise random per
# container, printed once to the log.
if [[ -n "${OCEAN_BROWSER_VNC_SECRETS:-}" ]]; then
  if [[ "${OCEAN_BROWSER_VNC_SECRETS}" != /tmp/* || "${OCEAN_BROWSER_VNC_SECRETS}" == *..* ]]; then
    echo "browser-pool: OCEAN_BROWSER_VNC_SECRETS must be a path under /tmp" >&2
    exit 1
  fi
  wait_for_owned_file "${OCEAN_BROWSER_VNC_SECRETS}"
  mv "${OCEAN_BROWSER_VNC_SECRETS}" "${VNC_PASSFILE}"
  VNC_AUTH=(-passwdfile "rm:${VNC_PASSFILE}")
else
  if [[ -n "${VNC_PASSWORD:-}" ]]; then
    vnc_secret="${VNC_PASSWORD}"
  else
    vnc_secret="$(openssl rand -hex 4)"
    echo "browser-pool: generated VNC password: ${vnc_secret}"
  fi
  x11vnc -storepasswd "${vnc_secret}" "${VNC_PASSFILE}" >/dev/null 2>&1
  unset vnc_secret
  VNC_AUTH=(-rfbauth "${VNC_PASSFILE}")
fi

# x11vnc listens on loopback only; noVNC is the sole exposed VNC path.
start x11vnc -display "${DISPLAY_VALUE}" -localhost -rfbport "${VNC_PORT}" \
  "${VNC_AUTH[@]}" -forever -shared -noxdamage -quiet

start websockify --web "${NOVNC_WEB}" "0.0.0.0:${NOVNC_PORT}" "127.0.0.1:${VNC_PORT}"

# --no-sandbox: the container has no user namespaces or SYS_ADMIN by default.
DISPLAY="${DISPLAY_VALUE}" start chromium \
  --no-sandbox \
  --disable-dev-shm-usage \
  --no-first-run \
  --no-default-browser-check \
  --remote-debugging-address=0.0.0.0 \
  --remote-debugging-port="${CDP_PORT}" \
  --user-data-dir="${PROFILE_DIR}" \
  --window-size=1280,800 \
  about:blank

# Headful Chromium keeps DevTools on 127.0.0.1 even with
# --remote-debugging-address=0.0.0.0. Forward the container's non-loopback
# address to it on the same port, so the published 9222 reaches CDP. The
# wildcard address cannot be used: it would collide with Chromium's bind.
CDP_BIND_ADDR="$(python3 -c 'import socket; print(socket.gethostbyname(socket.gethostname()))')"
start python3 -u -c '
import socket, sys, threading

def pipe(src, dst):
    try:
        while True:
            data = src.recv(65536)
            if not data:
                break
            dst.sendall(data)
    except OSError:
        pass
    finally:
        for sock in (src, dst):
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            sock.close()

bind = (sys.argv[1], int(sys.argv[2]))
target = ("127.0.0.1", int(sys.argv[2]))
server = socket.socket()
server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
server.bind(bind)
server.listen(64)
while True:
    client, _ = server.accept()
    try:
        upstream = socket.create_connection(target)
    except OSError:
        client.close()
        continue
    threading.Thread(target=pipe, args=(client, upstream), daemon=True).start()
    threading.Thread(target=pipe, args=(upstream, client), daemon=True).start()
' "${CDP_BIND_ADDR}" "${CDP_PORT}"

# Report ready only after the forwarded CDP endpoint, the VNC backend behind
# noVNC, and noVNC itself answer, and every started child is still running.
wait_for_http "http://${CDP_BIND_ADDR}:${CDP_PORT}/json/version" "CDP"
wait_for_rfb "${VNC_PORT}"
wait_for_http "http://127.0.0.1:${NOVNC_PORT}/vnc.html" "noVNC"
require_children_running

echo "browser-pool: ready (CDP ${CDP_BIND_ADDR}:${CDP_PORT}, noVNC ${NOVNC_PORT})"

# Exit as soon as any child stops so the pool can recycle the container.
wait -n "${PIDS[@]}" || true
echo "browser-pool: a child process exited; stopping" >&2
exit 1
