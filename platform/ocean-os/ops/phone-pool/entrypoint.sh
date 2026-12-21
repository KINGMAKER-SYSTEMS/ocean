#!/usr/bin/env bash
# Starts the phone viewer. It takes the VNC password file the pool sends over
# `docker exec` stdin, waits for the phone's adbd (same network namespace) to
# finish booting, then runs Xvfb, scrcpy (restarted here if the phone drops
# it), x11vnc (loopback only) and noVNC on 6080. It waits until readiness is
# proven, then until any child exits, so the pool can reap the box. It tears
# the rest down and removes the runtime directory on every exit path.
# Secrets are never printed and never taken from the environment.
set -euo pipefail

DISPLAY_VALUE="${DISPLAY:-:0}"
SERIAL="${PHONE_SERIAL:-127.0.0.1:5555}"
SCREEN="${PHONE_SCREEN:-720x1280}"
BOOT_TIMEOUT="${PHONE_BOOT_TIMEOUT:-180}"
SCRCPY_MAX_FAILURES=5
VNC_PORT=5900
NOVNC_PORT=6080
NOVNC_WEB=/usr/share/novnc

if [[ ! "${SCREEN}" =~ ^([0-9]{3,4})x([0-9]{3,4})$ ]]; then
  echo "phone-viewer: PHONE_SCREEN must look like 720x1280" >&2
  exit 1
fi
WIDTH="${BASH_REMATCH[1]}"
HEIGHT="${BASH_REMATCH[2]}"

# adb keys and VNC passwords must never reach the container's writable overlay.
if ! awk '$2 == "/tmp" && $3 == "tmpfs" { found = 1 } END { exit !found }' /proc/mounts; then
  echo "phone-viewer: /tmp must be a tmpfs mount (run with --tmpfs /tmp)" >&2
  exit 1
fi

SECRETS="${OCEAN_PHONE_VNC_SECRETS:-}"
if [[ "${SECRETS}" != /tmp/* || "${SECRETS}" == *..* ]]; then
  echo "phone-viewer: OCEAN_PHONE_VNC_SECRETS must name a path under /tmp" >&2
  exit 1
fi

RUNTIME_DIR="$(mktemp -d /tmp/phone-viewer.XXXXXX)"
VNC_PASSFILE="${RUNTIME_DIR}/vnc.passwords"
export HOME="${RUNTIME_DIR}/home"
mkdir -p "${HOME}"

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
  adb kill-server >/dev/null 2>&1 || true
  rm -rf "${RUNTIME_DIR}"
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
  echo "phone-viewer: timed out waiting for ${socket}" >&2
  return 1
}

# Succeeds once adb sees the phone and Android reports sys.boot_completed=1.
wait_for_boot() {
  local deadline=$((SECONDS + BOOT_TIMEOUT))
  while ((SECONDS < deadline)); do
    adb connect "${SERIAL}" >/dev/null 2>&1 || true
    if [[ "$(adb -s "${SERIAL}" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" == "1" ]]; then
      return 0
    fi
    sleep 1
  done
  echo "phone-viewer: phone at ${SERIAL} did not finish booting in ${BOOT_TIMEOUT}s" >&2
  return 1
}

# Succeeds once a regular file we own (not a symlink) exists at the path.
wait_for_owned_file() {
  local path="$1" attempt
  for attempt in $(seq 1 300); do
    [[ -f "${path}" && ! -L "${path}" && -O "${path}" ]] && return 0
    sleep 0.1
  done
  echo "phone-viewer: timed out waiting for ${path}" >&2
  return 1
}

# Runs scrcpy and restarts it when the phone drops the stream (for example
# after Android restarts). A run that lasted a minute resets the count; after
# SCRCPY_MAX_FAILURES quick failures in a row it gives up, so the container
# exits and the pool reaps the box.
supervise_scrcpy() {
  local failures=0 started
  while ((failures < SCRCPY_MAX_FAILURES)); do
    wait_for_boot || true
    started=${SECONDS}
    DISPLAY="${DISPLAY_VALUE}" scrcpy \
      --serial "${SERIAL}" \
      --no-audio \
      --no-clipboard-autosync \
      --window-borderless \
      --window-x 0 --window-y 0 \
      --window-width "${WIDTH}" --window-height "${HEIGHT}" \
      --max-fps 15 \
      --video-bit-rate 4M \
      --render-driver software || true
    if ((SECONDS - started >= 60)); then
      failures=0
    else
      failures=$((failures + 1))
    fi
    echo "phone-viewer: scrcpy stopped; restarting (${failures}/${SCRCPY_MAX_FAILURES})" >&2
    sleep 2
  done
  echo "phone-viewer: scrcpy keeps failing; stopping" >&2
  return 1
}

# Succeeds once the URL answers with an HTTP 2xx; ignores environment proxies.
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
  echo "phone-viewer: ${name} never became ready at ${url}" >&2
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
  echo "phone-viewer: VNC backend never answered RFB on 127.0.0.1:${port}" >&2
  return 1
}

require_children_running() {
  local pid
  for pid in "${PIDS[@]}"; do
    if ! kill -0 "${pid}" 2>/dev/null; then
      echo "phone-viewer: a required child process exited before ready" >&2
      return 1
    fi
  done
}

# The x11vnc password file: the control password, then __BEGIN_VIEWONLY__ and
# the view-only password, so x11vnc itself enforces view-only. The pool
# writes it over `docker exec` stdin; x11vnc deletes it once read (rm:).
wait_for_owned_file "${SECRETS}"
mv "${SECRETS}" "${VNC_PASSFILE}"

adb start-server >/dev/null
wait_for_boot

start Xvfb "${DISPLAY_VALUE}" -screen 0 "${WIDTH}x${HEIGHT}x24" -nolisten tcp -ac
wait_for_socket "/tmp/.X11-unix/X${DISPLAY_VALUE#:}"

start supervise_scrcpy

start x11vnc -display "${DISPLAY_VALUE}" -localhost -rfbport "${VNC_PORT}" \
  -passwdfile "rm:${VNC_PASSFILE}" -forever -shared -noxdamage -quiet

start websockify --web "${NOVNC_WEB}" "0.0.0.0:${NOVNC_PORT}" "127.0.0.1:${VNC_PORT}"

wait_for_rfb "${VNC_PORT}"
wait_for_http "http://127.0.0.1:${NOVNC_PORT}/vnc.html" "noVNC"
require_children_running

echo "phone-viewer: ready (phone ${SERIAL}, noVNC ${NOVNC_PORT})"

wait -n "${PIDS[@]}" || true
echo "phone-viewer: a child process exited; stopping" >&2
exit 1
