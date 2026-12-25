#!/usr/bin/env bash
# Install the latest Ocean release, then update the local daemon when safe.
set -euo pipefail

PKG="@kingmaker-systems/ocean"
could_not_restart() { echo "package installed; could not restart daemon ($*)"; exit 0; }
installed_only() {
  if "$AUTO" && "$already_current"; then exit 0; fi
  could_not_restart "$@"
}
log() { :; } # The package command emits one outcome line.

AUTO=false
SCHEDULE=true
case "${1:-}" in
  "") ;;
  --auto) AUTO=true; SCHEDULE=false ;;
  --no-schedule | --unschedule) SCHEDULE=false ;;
  *) echo "usage: ocean-update [--auto | --no-schedule | --unschedule]" >&2; exit 2 ;;
esac
if (( $# > 1 )); then
  echo "usage: ocean-update [--auto | --no-schedule | --unschedule]" >&2
  exit 2
fi

umask 077
KERNEL="$(uname -s)"
UPDATE_LABEL=dev.risingtides.ocean-update
SOURCE_LABEL=dev.risingtides.ocean-daemon-update
DOMAIN="gui/$(id -u)"
LAUNCH_DIR="$HOME/Library/LaunchAgents"
UPDATE_PLIST="$LAUNCH_DIR/$UPDATE_LABEL.plist"
UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"

if "$AUTO"; then
  case "$KERNEL" in
    Darwin) logfile="$HOME/Library/Logs/ocean-update.log" ;;
    Linux) logfile="$HOME/.local/state/ocean/update.log" ;;
    *) echo "Ocean automatic updates require macOS or Linux" >&2; exit 1 ;;
  esac
  mkdir -p "${logfile%/*}"
  exec </dev/null >>"$logfile" 2>&1
  cd "$HOME"
  export CI=1 GIT_TERMINAL_PROMPT=0
fi

source_updater_present() {
  case "$KERNEL" in
    Darwin)
      [[ -e "$LAUNCH_DIR/$SOURCE_LABEL.plist" ]] ||
        launchctl print "$DOMAIN/$SOURCE_LABEL" >/dev/null 2>&1 ;;
    Linux)
      [[ -e "$UNIT_DIR/ocean-daemon-update.timer" || -e "$UNIT_DIR/ocean-daemon-update.service" ]] ||
        systemctl --user is-active --quiet ocean-daemon-update.timer >/dev/null 2>&1 ;;
    *) return 1 ;;
  esac
}

unload_launch_agent() {
  if launchctl print "$DOMAIN/$UPDATE_LABEL" >/dev/null 2>&1; then
    launchctl bootout "$DOMAIN/$UPDATE_LABEL"
  fi
}

remove_schedule() {
  case "$KERNEL" in
    Darwin)
      unload_launch_agent && rm -f "$UPDATE_PLIST"
      ;;
    Linux)
      [[ -e "$UNIT_DIR/ocean-update.timer" || -e "$UNIT_DIR/ocean-update.service" ]] || return 0
      if [[ -e "$UNIT_DIR/ocean-update.timer" ]]; then
        systemctl --user disable --now ocean-update.timer || return
      fi
      if [[ -e "$UNIT_DIR/ocean-update.service" ]]; then
        systemctl --user stop ocean-update.service || return
      fi
      rm -f "$UNIT_DIR/ocean-update.timer" "$UNIT_DIR/ocean-update.service" &&
        systemctl --user daemon-reload
      ;;
    *) return 1 ;;
  esac
}

install_schedule() {
  [[ -x "$UPDATE_COMMAND" ]] || return 1
  python3 - "$KERNEL" "$UPDATE_COMMAND" "$UPDATE_PLIST" "$UNIT_DIR" "$UPDATE_LABEL" <<'PY_SCHEDULE' || return
import json
import os
from pathlib import Path
import plistlib
import sys
import tempfile

kernel, command, plist, unit_dir, label = sys.argv[1:]
home = os.environ["HOME"]
# An Ocean shell puts the delete guard first. The schedule outlives that shell
# and removes temporary files of its own, so leave the guard's folder out.
path = ":".join(folder for folder in os.environ["PATH"].split(":")
                if not os.path.exists(os.path.join(folder, "ocean-delete-guard")))

def replace(destination, contents):
    destination = Path(destination)
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=destination.parent, delete=False) as output:
        temporary = Path(output.name)
        try:
            output.write(contents)
            output.close()
            temporary.replace(destination)
        finally:
            temporary.unlink(missing_ok=True)

if kernel == "Darwin":
    replace(plist, plistlib.dumps(dict(
        Label=label, ProgramArguments=[command, "--auto"], WorkingDirectory=home,
        EnvironmentVariables={"PATH": path}, StartInterval=1800, RunAtLoad=True,
    )))
elif kernel == "Linux":
    def quote(value):
        return json.dumps(value.replace("%", "%%"), ensure_ascii=False)

    directory = Path(unit_dir)
    replace(directory / "ocean-update.service", f"""[Unit]
Description=Update Ocean
[Service]
Type=oneshot
WorkingDirectory=%h
Environment={quote("PATH=" + path)}
ExecStart=:{quote(command)} --auto
""".encode())
    replace(directory / "ocean-update.timer", b"""[Unit]
Description=Update Ocean every 30 minutes
[Timer]
OnCalendar=*-*-* *:00,30:00
Persistent=true
[Install]
WantedBy=timers.target
""")
else:
    sys.exit(1)
PY_SCHEDULE
  case "$KERNEL" in
    Darwin) unload_launch_agent && launchctl bootstrap "$DOMAIN" "$UPDATE_PLIST" ;;
    Linux) systemctl --user daemon-reload && systemctl --user enable --now ocean-update.timer ;;
  esac
}

finish() {
  local status=$?
  if [[ -n "${HELD_LOCK:-}" ]]; then
    release_lock "$HELD_LOCK" 2>/dev/null || true
  fi
  # RunAtLoad may start another update immediately. Finish the current update first.
  if "$SCHEDULE"; then
    if install_schedule >/dev/null 2>&1; then
      echo "Ocean updates scheduled every 30 minutes."
    else
      echo "Could not schedule Ocean updates; check that your user service manager is available." >&2
      exit 1
    fi
  fi
  exit "$status"
}

# Lock the package update and schedule changes across manual and automatic runs.
# A timer that fires while an update is running can try again at its next tick.
state_dir="$HOME/.local/state/ocean"
mkdir -p "$state_dir"
exec 9>>"$state_dir/update.lock"
if "$AUTO"; then
  lock_mode=auto
else
  lock_mode=manual
fi
if python3 - "$lock_mode" <<'PY_LOCK'
import fcntl
import sys

try:
    fcntl.flock(9, fcntl.LOCK_EX | (fcntl.LOCK_NB if sys.argv[1] == "auto" else 0))
except BlockingIOError:
    sys.exit(2)
PY_LOCK
then
  :
else
  status=$?
  if [[ "$status" == 2 ]]; then exit 0; fi
  echo "Could not lock the Ocean updater." >&2
  exit 1
fi

if [[ "${1:-}" == --unschedule ]]; then
  if ! remove_schedule >/dev/null 2>&1; then
    echo "Could not remove the Ocean update schedule." >&2
    exit 1
  fi
  exit 0
fi

real_path() {
  python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$1"
}
SCRIPT="$(real_path "${BASH_SOURCE[0]}" 2>/dev/null || true)"
ORIGINAL_BIN=
if [[ -n "$SCRIPT" ]]; then
  ORIGINAL_BIN="$(real_path "${SCRIPT%/*}/bin/ocean-daemon" 2>/dev/null || true)"
fi
if command -v bun >/dev/null 2>&1; then
  MANAGER=bun
  install=(bun add -g)
elif command -v npm >/dev/null 2>&1; then
  MANAGER=npm
  install=(npm install -g)
else
  echo "error: neither bun nor npm found on PATH" >&2
  exit 1
fi

package_location() {
  if [[ "$MANAGER" == bun ]]; then
    GLOBAL_BIN="$(bun pm bin -g 2>/dev/null)" && [[ "$GLOBAL_BIN" == /* ]] || return 1
    UPDATE_COMMAND="$GLOBAL_BIN/ocean-update"
    INSTALLED_SCRIPT="$(real_path "$UPDATE_COMMAND")" || return 1
    PACKAGE_DIR="${INSTALLED_SCRIPT%/*}"
  else
    GLOBAL_ROOT="$(npm root -g 2>/dev/null)" && [[ "$GLOBAL_ROOT" == /* ]] || return 1
    PACKAGE_DIR="$GLOBAL_ROOT/$PKG"
    UPDATE_COMMAND="$PACKAGE_DIR/ocean-update.sh"
  fi
}

already_current=false
if "$AUTO" && package_location; then
  installed_version="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$PACKAGE_DIR/package.json" 2>/dev/null || true)"
  if [[ "$MANAGER" == bun ]]; then
    latest_version="$(bun info "$PKG@latest" --json 2>/dev/null |
      python3 -c 'import json,sys; print(json.load(sys.stdin)["version"])' 2>/dev/null || true)"
  else
    latest_version="$(npm view "$PKG@latest" version 2>/dev/null || true)"
  fi
  if [[ "$installed_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ && "$installed_version" == "$latest_version" ]]; then
    already_current=true
  fi
fi

if ! "$already_current"; then
  "${install[@]}" "$PKG@latest" </dev/null >/dev/null 2>&1 ||
    { echo "Ocean package install failed via $MANAGER" >&2; exit 1; }
fi
if ! "$already_current" && ! package_location; then
  if "$SCHEDULE"; then
    echo "Ocean package installed; could not locate ocean-update to schedule it" >&2
    exit 1
  fi
  could_not_restart "installed package directory unavailable"
fi
if "$SCHEDULE"; then
  trap finish EXIT
fi

if source_updater_present; then
  if ! "$AUTO" || ! "$already_current"; then
    echo "Ocean package update is TUI-only; the source updater manages the daemon."
  fi
  exit 0
fi

HELPER="$PACKAGE_DIR/ocean-daemon-update-common.sh"
[[ -r "$HELPER" ]] || installed_only "shared helper unavailable"
source "$HELPER" >/dev/null 2>&1 || installed_only "shared helper unavailable"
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
) || installed_only "installed release revision unavailable"

BIND="${OCEAN_UPDATE_BIND:-127.0.0.1:4780}"
[[ "$BIND" =~ ^(127\.0\.0\.1|localhost|\[::1\]):([0-9]{1,5})$ ]] ||
  could_not_restart "daemon address must be local"
PORT="${BASH_REMATCH[2]}"
IDLE_MAX_WAIT="${OCEAN_UPDATE_IDLE_MAX_WAIT:-900}"
HEALTH_TIMEOUT="${OCEAN_UPDATE_HEALTH_TIMEOUT:-60}"
GUARD_TIMEOUT="${OCEAN_UPDATE_GUARD_TIMEOUT:-150}"
UNLOAD_TIMEOUT="${OCEAN_UPDATE_UNLOAD_TIMEOUT:-60}"
BOOTSTRAP_TIMEOUT="${OCEAN_UPDATE_BOOTSTRAP_TIMEOUT:-10}"
for seconds in "$IDLE_MAX_WAIT" "$HEALTH_TIMEOUT" "$GUARD_TIMEOUT" "$UNLOAD_TIMEOUT" "$BOOTSTRAP_TIMEOUT"; do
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
rev = body.get("revision", body.get("rev"))
length = 40 if "revision" in body else 12
if not isinstance(rev, str) or len(rev) != length or not re.fullmatch(r"[0-9a-f]+", rev):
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

RUNNING="$(health)" || installed_only "running daemon health unavailable"
read -r PREVIOUS OLD_VERSION <<< "$RUNNING"
if [[ "$PREVIOUS" == "$TARGET" ]]; then
  if ! "$AUTO"; then
    echo "already current"
  elif ! "$already_current"; then
    printf 'updated Ocean package to %s\n' "$NEW_VERSION"
  fi
  exit 0
fi

# Each try stops the daemon twice, so scheduled runs wait for a newer version or
# a day. A full disk or a busy computer can stop a good guard for a while.
GUARD_REJECTED="$state_dir/update-guard-rejected"
if "$AUTO" && [[ -n "$(find "$GUARD_REJECTED" -mtime -1 2>/dev/null)" &&
     "$(<"$GUARD_REJECTED")" == "$TARGET" ]]; then
  echo "daemon stays on $OLD_VERSION; the delete guard of $NEW_VERSION did not work"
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

LABEL="dev.risingtides.ocean-daemon"
LIBEXEC="$(real_path "$HOME/.local/libexec/ocean-daemon")"
PLIST_DST="$HOME/Library/LaunchAgents/$LABEL.plist"
LOCK="$LIBEXEC/.install-lock"
PID="$(listener_pid)" && STAMP="$(process_stamp "$PID")" ||
  could_not_restart "could not identify a single owned listener"

supervisor() {
  local job status=0 unit_pid
  case "$KERNEL" in
    Darwin)
      job="$(timeout "$BOOTSTRAP_TIMEOUT" launchctl print "$DOMAIN/$LABEL" 2>/dev/null)" || status=$?
      case "$status" in
        0)
          [[ "$(awk '$1 == "pid" && $2 == "=" {print $3}' <<< "$job")" == "$PID" && -f "$PLIST_DST" ]] || return 1
          echo launchd ;;
        113) ;;
        *) return 1 ;;
      esac ;;
    Linux)
      unit_pid="$(timeout "$BOOTSTRAP_TIMEOUT" systemctl --user show -p MainPID --value ocean-daemon.service 2>/dev/null || true)"
      if [[ "$unit_pid" == "$PID" ]]; then
        echo systemd
      elif [[ "$unit_pid" =~ ^[1-9][0-9]*$ ]] ||
           grep -q '/ocean-daemon\.service\(/\|$\)' "/proc/$PID/cgroup" 2>/dev/null; then
        return 1
      fi ;;
    *) return 1 ;;
  esac
}
SERVICE_MANAGER="$(supervisor)" || could_not_restart "could not verify listener supervision"

# Darwin reports mapped executable text paths. Linux exposes the executable
# even after the package replaces its inode.
listener_uses() {
  [[ -n "$1" ]] || return 1
  if [[ "$KERNEL" == Darwin ]]; then
    lsof -nP -a -p "$PID" -d txt -Fn 2>/dev/null |
      grep -Fx -e "n$1" -e "n$1 (deleted)" >/dev/null
  else
    local executable
    executable="$(readlink "/proc/$PID/exe" 2>/dev/null)" || return 1
    [[ "${executable% (deleted)}" == "$1" ]]
  fi
}

if [[ -z "$SERVICE_MANAGER" ]]; then
  listener_uses "$BIN" || listener_uses "$ORIGINAL_BIN" ||
    could_not_restart "listener is outside the package installation"
fi

busy() { echo "daemon busy, will retry"; exit 0; }
start_idle_deadline && idle wait >/dev/null || busy
mkdir -p "$LIBEXEC" 2>/dev/null && take_lock "$LOCK" 2>/dev/null || could_not_restart "daemon update lock is busy"
HELD_LOCK="$LOCK"
trap finish EXIT

same_listener() {
  [[ "$(listener_pid)" == "$PID" && "$(process_stamp "$PID")" == "$STAMP" ]]
}
confirm_idle_listener() {
  if source_updater_present; then could_not_restart "source updater manages the daemon"; fi
  [[ "$(health)" == "$RUNNING" ]] || could_not_restart "running daemon changed during update"
  idle recheck >/dev/null || busy
  local manager
  manager="$(supervisor)" && [[ "$manager" == "$SERVICE_MANAGER" ]] && same_listener ||
    could_not_restart "running daemon changed during update"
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
  publish_artifact "$BIN" "$DEST_BIN" 2>/dev/null || could_not_restart "could not publish release artifact"
  confirm_idle_listener
  listener_uses "$PREVIOUS_BIN" || could_not_restart "listener executable changed"
  rollback_release() {
    trap '' INT TERM
    if restore_previous "$PREVIOUS_LINK" "$PREVIOUS" >/dev/null 2>&1; then
      echo "daemon update failed; rolled back to $OLD_VERSION"
    else
      echo "daemon update failed; rollback could not verify recovery"
    fi
    exit 1
  }
  trap rollback_release INT TERM
  restart_selected "$DEST_BIN" >/dev/null 2>&1 && wait_healthy "$TARGET" "$HEALTH_TIMEOUT" ||
    rollback_release
  if ! wait_guard "$GUARD_TIMEOUT"; then
    printf '%s\n' "$TARGET" 2>/dev/null >"$GUARD_REJECTED" || true
    rollback_release
  fi
  trap - INT TERM
else
  confirm_idle_listener
  listener_uses "$BIN" || listener_uses "$ORIGINAL_BIN" || could_not_restart "listener executable changed"
  same_listener || could_not_restart "running daemon changed during update"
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
  if ! wait_guard "$GUARD_TIMEOUT"; then
    echo "daemon update failed; the new revision's delete guard does not work"
    exit 1
  fi
fi
printf 'updated daemon %s → %s\n' "$OLD_VERSION" "$NEW_VERSION"
