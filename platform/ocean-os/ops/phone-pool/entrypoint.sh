#!/usr/bin/env bash
# Starts the phone viewer: waits for the phone's adbd (same network namespace)
# to finish booting, then runs Xvfb, scrcpy, x11vnc (loopback only) and noVNC
# on 6080. Waits until readiness is proven, then until any child exits, so
# Docker's restart policy brings the viewer back if the phone drops scrcpy.
# Tears the rest down and removes the runtime directory on every exit path.
set -euo pipefail

DISPLAY_VALUE="${DISPLAY:-:0}"
SERIAL="${PHONE_SERIAL:-127.0.0.1:5555}"
SCREEN="${PHONE_SCREEN:-720x1280}"
BOOT_TIMEOUT="${PHONE_BOOT_TIMEOUT:-180}"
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

adb start-server >/dev/null
wait_for_boot

start Xvfb "${DISPLAY_VALUE}" -screen 0 "${WIDTH}x${HEIGHT}x24" -nolisten tcp -ac
wait_for_socket "/tmp/.X11-unix/X${DISPLAY_VALUE#:}"

DISPLAY="${DISPLAY_VALUE}" start scrcpy \
  --serial "${SERIAL}" \
  --no-audio \
  --no-clipboard-autosync \
  --window-borderless \
  --window-x 0 --window-y 0 \
  --window-width "${WIDTH}" --window-height "${HEIGHT}" \
  --max-fps 15 \
  --video-bit-rate 4M \
  --render-driver software

# Control password first; lines after __BEGIN_VIEWONLY__ are view-only, so
# view-only is enforced by x11vnc, not by the noVNC client.
if [[ -n "${VNC_PASSWORD:-}" ]]; then
  control_secret="${VNC_PASSWORD}"
else
  control_secret="$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
  echo "phone-viewer: generated VNC control password: ${control_secret}"
fi
if [[ -n "${VNC_VIEW_PASSWORD:-}" ]]; then
  view_secret="${VNC_VIEW_PASSWORD}"
else
  view_secret="$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
  echo "phone-viewer: generated VNC view password: ${view_secret}"
fi
# VNC authentication only uses the first 8 characters of a password.
if [[ "${control_secret:0:8}" == "${view_secret:0:8}" ]]; then
  echo "phone-viewer: control and view passwords must differ in their first 8 characters" >&2
  exit 1
fi
(umask 077 && printf '%s\n__BEGIN_VIEWONLY__\n%s\n' "${control_secret}" "${view_secret}" > "${VNC_PASSFILE}")
unset control_secret view_secret

start x11vnc -display "${DISPLAY_VALUE}" -localhost -rfbport "${VNC_PORT}" \
  -passwdfile "${VNC_PASSFILE}" -forever -shared -noxdamage -quiet

start websockify --web "${NOVNC_WEB}" "0.0.0.0:${NOVNC_PORT}" "127.0.0.1:${VNC_PORT}"

wait_for_rfb "${VNC_PORT}"
wait_for_http "http://127.0.0.1:${NOVNC_PORT}/vnc.html" "noVNC"
require_children_running

echo "phone-viewer: ready (phone ${SERIAL}, noVNC ${NOVNC_PORT})"

wait -n "${PIDS[@]}" || true
echo "phone-viewer: a child process exited; stopping" >&2
exit 1
