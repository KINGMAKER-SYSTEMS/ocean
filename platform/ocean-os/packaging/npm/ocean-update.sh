#!/usr/bin/env bash
# Install the latest Ocean release, then update the local daemon when safe.
set -euo pipefail

PKG="@kingmaker-systems/ocean"
could_not_restart() { echo "package installed; could not restart daemon ($*)"; exit 0; }
log() { :; } # The package command emits one outcome line.

real_path() {
  python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$1"
}
SCRIPT="$(real_path "${BASH_SOURCE[0]}" 2>/dev/null || true)"
if command -v bun >/dev/null 2>&1; then
  bun add -g "$PKG@latest" >/dev/null 2>&1 || { echo "Ocean package install failed via Bun" >&2; exit 1; }
  MANAGER=bun
elif command -v npm >/dev/null 2>&1; then
  npm install -g "$PKG@latest" >/dev/null 2>&1 || { echo "Ocean package install failed via npm" >&2; exit 1; }
  MANAGER=npm
else
  echo "error: neither bun nor npm found on PATH" >&2
  exit 1
fi

umask 077
HELPER="${SCRIPT%/*}/ocean-daemon-update-common.sh"
[[ -n "$SCRIPT" && -r "$HELPER" ]] || could_not_restart "shared helper unavailable"
source "$HELPER" 2>/dev/null || could_not_restart "shared helper unavailable"
if [[ "$MANAGER" == bun ]]; then
  GLOBAL_BIN="$(bun pm bin -g 2>/dev/null)" || could_not_restart "Bun bin directory unavailable"
  INSTALLED_SCRIPT="$(real_path "$GLOBAL_BIN/ocean-update")"
  PACKAGE_DIR="${INSTALLED_SCRIPT%/*}"
else
  PACKAGE_DIR="$(npm root -g 2>/dev/null)/$PKG" || could_not_restart "npm package directory unavailable"
fi
BIN="$(real_path "$PACKAGE_DIR/bin/ocean-daemon")"
[[ -x "$BIN" ]] || could_not_restart "installed binary unavailable"

read -r TARGET NEW_VERSION < <(python3 - "$PACKAGE_DIR/package.json" 2>/dev/null <<'PY'
import json, re, sys

with open(sys.argv[1]) as manifest:
    package = json.load(manifest)
revision = package["oceanRevision"]
version = package["version"]
if (package["name"] != "@kingmaker-systems/ocean"
        or not re.fullmatch(r"[0-9a-f]{40}", revision)
        or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version)):
    sys.exit(1)
print(revision, version)
PY
) || could_not_restart "installed release revision unavailable"

BIND="${OCEAN_UPDATE_BIND:-127.0.0.1:4780}"
[[ "$BIND" =~ ^(127\.0\.0\.1|localhost|\[::1\]):([0-9]{1,5})$ ]] ||
  could_not_restart "daemon address must be local"
PORT="${BASH_REMATCH[2]}"
IDLE_MAX_WAIT="${OCEAN_UPDATE_IDLE_MAX_WAIT:-900}"
HEALTH_TIMEOUT="${OCEAN_UPDATE_HEALTH_TIMEOUT:-60}"
UNLOAD_TIMEOUT="${OCEAN_UPDATE_UNLOAD_TIMEOUT:-60}"
BOOTSTRAP_TIMEOUT="${OCEAN_UPDATE_BOOTSTRAP_TIMEOUT:-10}"
for seconds in "$IDLE_MAX_WAIT" "$HEALTH_TIMEOUT" "$UNLOAD_TIMEOUT" "$BOOTSTRAP_TIMEOUT"; do
  [[ "$seconds" =~ ^(0|[1-9][0-9]{0,2})$ ]] || could_not_restart "invalid timeout"
done
(( IDLE_MAX_WAIT <= 900 )) || IDLE_MAX_WAIT=900

health() {
  curl --noproxy '*' -fsS -m "${1:-3}" "http://$BIND/health" 2>/dev/null |
    python3 -c '
import json, re, sys
body = json.load(sys.stdin)
if body.get("ok") is not True or body.get("service") != "ocean-daemon":
    sys.exit(1)
# Older daemons provide only rev. Accept it for rollback verification,
# but a package promotion must report the full revision.
rev = body.get("revision") or body.get("rev")
if not re.fullmatch(r"[0-9a-f]{12}(?:[0-9a-f]{28})?", rev):
    sys.exit(1)
version = body.get("release") or body.get("version")
print(rev, version if isinstance(version, str) and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version) else rev[:12])
' 2>/dev/null
}

wait_healthy() {
  local deadline=$((SECONDS + $2)) remaining observed
  while (( (remaining = deadline - SECONDS) > 0 )); do
    (( remaining <= 3 )) || remaining=3
    observed="$(health "$remaining")" && [[ "${observed%% *}" == "$1" ]] && return 0
    sleep 1
  done
  return 1
}

RUNNING="$(health)" || could_not_restart "running daemon health unavailable"
read -r PREVIOUS OLD_VERSION <<< "$RUNNING"
if [[ "$PREVIOUS" == "$TARGET" ]]; then
  echo "already current"
  exit 0
fi

listener_pid() {
  local pid
  pid="$(lsof -nP -iTCP:"$PORT" -sTCP:LISTEN -t 2>/dev/null | sort -u)" || return 1
  [[ "$pid" =~ ^[1-9][0-9]*$ ]] || return 1
  printf '%s\n' "$pid"
}

process_stamp() {
  # Include ownership and start time so a replaced/reused PID fails the recheck.
  local owner stamp
  read -r owner stamp < <(ps -p "$1" -o uid= -o lstart= 2>/dev/null) || return 1
  [[ "$owner" == "$(id -u)" && -n "$stamp" ]] || return 1
  printf '%s\n' "$stamp"
}

KERNEL="$(uname -s)"
LABEL="dev.risingtides.ocean-daemon"
DOMAIN="gui/$(id -u)"
LIBEXEC="$(real_path "$HOME/.local/libexec/ocean-daemon")"
PLIST_DST="$HOME/Library/LaunchAgents/$LABEL.plist"
LOCK="$LIBEXEC/.install-lock"
PID="$(listener_pid)" && STAMP="$(process_stamp "$PID")" ||
  could_not_restart "could not identify a single owned listener"

case "$KERNEL" in
  Darwin)
    JOB_STATUS=0
    JOB="$(timeout "$BOOTSTRAP_TIMEOUT" launchctl print "$DOMAIN/$LABEL" 2>/dev/null)" || JOB_STATUS=$?
    case "$JOB_STATUS" in
      0)
        [[ "$(awk '$1 == "pid" && $2 == "=" {print $3}' <<< "$JOB")" == "$PID" && -f "$PLIST_DST" ]] ||
          could_not_restart "LaunchAgent does not own the listener"
        SERVICE_MANAGER=launchd ;;
      113) SERVICE_MANAGER= ;;
      *) could_not_restart "LaunchAgent status unavailable" ;;
    esac ;;
  Linux)
    SERVICE_MANAGER=
    UNIT_PID="$(timeout "$BOOTSTRAP_TIMEOUT" systemctl --user show -p MainPID --value ocean-daemon.service 2>/dev/null || true)"
    if [[ "$UNIT_PID" == "$PID" ]]; then
      SERVICE_MANAGER=systemd
    elif [[ "$UNIT_PID" =~ ^[1-9][0-9]*$ ]] ||
         grep -q '/ocean-daemon\.service\(/\|$\)' "/proc/$PID/cgroup" 2>/dev/null; then
      could_not_restart "systemd user unit does not own the listener"
    fi ;;
  *) could_not_restart "unsupported operating system" ;;
esac

# Darwin reports mapped executable text paths. Linux exposes the executable
# even after the package replaces its inode.
listener_uses() {
  if [[ "$KERNEL" == Darwin ]]; then
    lsof -nP -a -p "$PID" -d txt -Fn 2>/dev/null |
      grep -Fx -e "n$1" -e "n$1 (deleted)" >/dev/null && return 0
    # A package reinstall may unlink the executable's vnode. Darwin still
    # exposes the original invocation path and the kernel's process name.
    local name invocation
    read -r name invocation < <(ps -ww -p "$PID" -o ucomm= -o comm= 2>/dev/null) || return 1
    [[ "$name" == ocean-daemon && "$invocation" == /* && "$(real_path "$invocation")" == "$1" ]]
  else
    local executable
    executable="$(readlink "/proc/$PID/exe" 2>/dev/null)" || return 1
    [[ "${executable% (deleted)}" == "$1" ]]
  fi
}

if [[ -z "$SERVICE_MANAGER" ]]; then
  ORIGINAL_BIN="$(real_path "${SCRIPT%/*}/bin/ocean-daemon")"
  listener_uses "$BIN" || listener_uses "$ORIGINAL_BIN" ||
    could_not_restart "listener is outside the package installation"
fi

busy() { echo "daemon busy, will retry"; exit 0; }
start_idle_deadline && idle wait >/dev/null || busy
mkdir -p "$LIBEXEC" 2>/dev/null && mkdir "$LOCK" 2>/dev/null || could_not_restart "daemon update lock is busy"
trap 'rmdir "$LOCK" 2>/dev/null || true' EXIT

same_listener() {
  [[ "$(listener_pid)" == "$PID" && "$(process_stamp "$PID")" == "$STAMP" ]]
}
confirm_idle_listener() {
  [[ "$(health)" == "$RUNNING" ]] || could_not_restart "running daemon changed during update"
  idle recheck >/dev/null || busy
  same_listener || could_not_restart "running daemon changed during update"
}

if [[ -n "$SERVICE_MANAGER" ]]; then
  PREVIOUS_LINK="$(readlink "$LIBEXEC/current" 2>/dev/null)" ||
    could_not_restart "supervised selection unavailable"
  PREVIOUS_BIN="$(real_path "$LIBEXEC/current")"
  PREVIOUS_SHA="${PREVIOUS_BIN##*/ocean-daemon-}"
  [[ "$PREVIOUS_SHA" =~ ^[0-9a-f]{40}$ && "$PREVIOUS_BIN" == "$LIBEXEC/ocean-daemon-$PREVIOUS_SHA" &&
     -x "$PREVIOUS_BIN" &&
     ( "$PREVIOUS" == "$PREVIOUS_SHA" || "$PREVIOUS" == "${PREVIOUS_SHA:0:12}" ) ]] && listener_uses "$PREVIOUS_BIN" ||
    could_not_restart "supervised selection does not match the listener"
  service_enabled || could_not_restart "supervised job is disabled or unavailable"
  DEST_BIN="$LIBEXEC/ocean-daemon-$TARGET"
  publish_artifact "$BIN" "$DEST_BIN" || could_not_restart "could not publish release artifact"
  confirm_idle_listener
  rollback_release() {
    trap '' INT TERM
    if restore_previous "$PREVIOUS_LINK" "$PREVIOUS"; then
      echo "daemon update failed; rolled back to $OLD_VERSION"
    else
      echo "daemon update failed; rollback could not verify recovery"
    fi
    exit 1
  }
  trap rollback_release INT TERM
  restart_selected "$DEST_BIN" && wait_healthy "$TARGET" "$HEALTH_TIMEOUT" || rollback_release
  trap - INT TERM
else
  listener_uses "$BIN" || listener_uses "$ORIGINAL_BIN" || could_not_restart "listener executable changed"
  confirm_idle_listener
  kill -TERM "$PID" 2>/dev/null || could_not_restart "could not signal the listener"
  deadline=$((SECONDS + UNLOAD_TIMEOUT))
  while [[ "$(process_stamp "$PID")" == "$STAMP" ]]; do
    (( SECONDS < deadline )) || could_not_restart "old daemon is still exiting"
    sleep 1
  done
  # Launch from neutral cwd with closed stdio and a detached session.
  if ! OCEAN_BIND="$BIND" python3 - "$BIN" "$HOME" 2>/dev/null <<'PY'
import subprocess, sys

subprocess.Popen([sys.argv[1]], cwd=sys.argv[2], start_new_session=True,
                 stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
PY
  then
    echo "daemon update failed; could not start the installed binary"
    exit 1
  fi
  if ! wait_healthy "$TARGET" "$HEALTH_TIMEOUT"; then
    echo "daemon update failed; new revision did not pass health verification"
    exit 1
  fi
fi
printf 'updated daemon %s → %s\n' "$OLD_VERSION" "$NEW_VERSION"
