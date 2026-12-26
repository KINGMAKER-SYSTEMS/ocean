#!/usr/bin/env bash
# Install or refresh only the source updater schedule: a systemd user timer on
# Linux, a LaunchAgent on macOS. Never change daemon policy or restart the daemon.
set -euo pipefail
umask 077
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
LIBEXEC="$HOME/.local/libexec/ocean-daemon"
STATE_DIR="$LIBEXEC/update"
LOCK="$LIBEXEC/.install-lock"
DOMAIN="gui/$(id -u)"
LABEL="dev.risingtides.ocean-daemon"
AGENTS="$HOME/Library/LaunchAgents"
UNLOAD_TIMEOUT="${OCEAN_UPDATE_UNLOAD_TIMEOUT:-60}"
BOOTSTRAP_TIMEOUT="${OCEAN_UPDATE_BOOTSTRAP_TIMEOUT:-10}"
log() { echo "$*" >&2; }
fail() { log "$2"; exit "$1"; }
source "$ROOT/packaging/npm/ocean-daemon-update-common.sh"

detect_supervisor && service_enabled ||
  fail 69 "Exactly one enabled Ocean daemon service is required ($LABEL on macOS, ocean-rs or ocean-daemon on Linux)."
[[ -L "$LIBEXEC/current" && -x "$LIBEXEC/current" ]] ||
  fail 64 'Provision the versioned artifact and current selection first; see ops/README.md.'
# Do not silently schedule updates for an ad-hoc binary the service never runs.
if [[ "$SERVICE_MANAGER" == systemd ]]; then
  command_line="$(systemctl --user show -p ExecStart --value "$SYSTEMD_UNIT")"
  [[ "$command_line" == *"path=$LIBEXEC/current ;"* ]] ||
    fail 64 'The daemon ExecStart must use ~/.local/libexec/ocean-daemon/current.'
else
  program="$(plutil -extract ProgramArguments.0 raw -o - "$AGENTS/$LABEL.plist" 2>/dev/null)" || program=""
  [[ "$program" == "$LIBEXEC/launch.sh" ]] ||
    fail 64 'The daemon LaunchAgent must run ~/.local/libexec/ocean-daemon/launch.sh.'
  # From here on every launchd call is about the update job, never the daemon.
  LABEL="$LABEL-update"
  PLIST_DST="$AGENTS/$LABEL.plist"
  label_enabled || fail 75 "$LABEL is disabled or its state is unknown."
fi

mkdir -p "$STATE_DIR"
# A run of the updater holds this lock while it switches versions, so the job is
# never unloaded in the middle of that.
take_lock "$LOCK" || fail 75 'Another install owns the shared lock.'
trap 'release_lock "$LOCK"' EXIT

if [[ "$SERVICE_MANAGER" == systemd ]]; then
  UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
  mkdir -p "$UNIT_DIR"
  # Atomic file replacement also makes refreshing a previously installed timer safe.
  for entry in \
    "ops/update-ocean-daemon.sh:$STATE_DIR/update-ocean-daemon.sh" \
    "packaging/npm/ocean-daemon-update-common.sh:$STATE_DIR/ocean-daemon-update-common.sh" \
    "deploy/ocean-daemon-update.service:$UNIT_DIR/ocean-daemon-update.service" \
    "deploy/ocean-daemon-update.timer:$UNIT_DIR/ocean-daemon-update.timer"; do
    source_path="${entry%%:*}"; dest="${entry#*:}"
    install -m 0700 "$ROOT/$source_path" "$dest.tmp"
    mv -f "$dest.tmp" "$dest"
  done
  systemctl --user daemon-reload
  systemctl --user enable --now ocean-daemon-update.timer
  echo "Installed Ocean source updater timer for $SYSTEMD_UNIT (20–25 minutes)."
  exit 0
fi

# --- macOS: replace the whole job, or leave the previous one as it was ----------
JOB_FILES=("$STATE_DIR/ocean-daemon-update-common.sh" "$STATE_DIR/update-ocean-daemon.sh" "$PLIST_DST")
STAGE=""
WAS_LOADED=0
REPLACING=0

unload_job() {
  timeout "$UNLOAD_TIMEOUT" launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
  wait_unloaded
}

load_job() {
  bootstrap_retry && timeout "$BOOTSTRAP_TIMEOUT" launchctl print "$DOMAIN/$LABEL" >/dev/null 2>&1
}

# Put the job's files from one folder in place, each by rename. Remove those it lacks.
put_files() {
  local path source
  for path in "${JOB_FILES[@]}"; do
    source="$1/${path##*/}"
    if [[ -e "$source" || -L "$source" ]]; then
      cp -pPR "$source" "$path.tmp" && mv -f "$path.tmp" "$path" || return 1
    else
      rm -f "$path.tmp" "$path" || return 1
    fi
  done
}

finish() {
  local status=$? restored=1
  trap '' HUP INT TERM
  set +e
  if [[ "$REPLACING" == 1 ]]; then
    unload_job || restored=0
    put_files "$STAGE/old" || restored=0
    if [[ "$restored" == 1 && "$WAS_LOADED" == 1 ]]; then load_job || restored=0; fi
    if [[ "$restored" == 1 ]]; then
      log 'Installation failed; the update schedule is as it was before.'
    else
      log "FATAL: cannot prove that the previous update schedule is back; its files are in $STAGE/old."
    fi
  fi
  [[ "$restored" == 0 || -z "$STAGE" ]] || rm -rf "$STAGE"
  release_lock "$LOCK"
  exit "$status"
}
trap finish EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

job_status=0
timeout "$BOOTSTRAP_TIMEOUT" launchctl print "$DOMAIN/$LABEL" >/dev/null 2>&1 || job_status=$?
case "$job_status" in
  0) WAS_LOADED=1 ;;
  113) ;;
  *) fail 70 "Cannot tell whether $LABEL is loaded (launchctl print: $job_status)." ;;
esac
[[ "$WAS_LOADED" == 0 || -f "$PLIST_DST" ]] ||
  fail 70 "$LABEL is loaded, but without its plist it could not be loaded again after a failure."

STAGE="$(mktemp -d "$STATE_DIR/.install.XXXXXX")"
mkdir "$STAGE/old" "$STAGE/new"
for path in "${JOB_FILES[@]}"; do
  [[ ! -e "$path" && ! -L "$path" ]] || cp -pPR "$path" "$STAGE/old/"
done
install -m 0700 "$ROOT/ops/update-ocean-daemon.sh" "$ROOT/packaging/npm/ocean-daemon-update-common.sh" "$STAGE/new/"
# launchd has no drop-in files, so the variables of an installed job stay.
python3 - "$ROOT/deploy/$LABEL.plist" "$PLIST_DST" "$HOME" > "$STAGE/new/$LABEL.plist" <<'PY' ||
import os, plistlib, sys
from xml.sax.saxutils import escape

template, installed, home = sys.argv[1:]
with open(template, "rb") as handle:
    job = plistlib.loads(handle.read().replace(b"__OCEAN_HOME__", escape(home).encode()))
if os.path.exists(installed):
    with open(installed, "rb") as handle:
        job["EnvironmentVariables"].update(plistlib.load(handle).get("EnvironmentVariables", {}))
plistlib.dump(job, sys.stdout.buffer)
PY
  fail 70 'Could not render the update job.'
plutil -lint "$STAGE/new/$LABEL.plist" >/dev/null || fail 70 'The rendered update job is not a valid plist.'
! grep -q '__OCEAN_' "$STAGE/new/$LABEL.plist" || fail 70 'The rendered update job still contains a placeholder.'

REPLACING=1
unload_job || exit 75
put_files "$STAGE/new" || fail 70 'Could not write the update job.'
load_job || fail 70 "$LABEL did not load."
REPLACING=0
echo "Installed Ocean source updater job $LABEL (every 10 minutes)."
