#!/usr/bin/env bash
# Install only the Linux source updater schedule; never change daemon policy.
set -euo pipefail
umask 077
[[ "$(uname -s)" == Linux ]] || { echo 'Linux systemd --user is required.' >&2; exit 69; }
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
LIBEXEC="$HOME/.local/libexec/ocean-daemon"
BOOTSTRAP_TIMEOUT=10
source "$ROOT/packaging/npm/ocean-daemon-update-common.sh"
detect_supervisor && service_enabled || {
  echo 'Exactly one enabled Ocean user service is required (ocean-rs or ocean-daemon).' >&2; exit 69;
}
[[ -L "$LIBEXEC/current" && -x "$LIBEXEC/current" ]] || {
  echo 'Provision the versioned artifact and current selection first; see ops/README.md.' >&2; exit 64;
}
# Do not silently schedule updates for an ad-hoc binary the service never runs.
command_line="$(systemctl --user show -p ExecStart --value "$SYSTEMD_UNIT")"
[[ "$command_line" == *"path=$LIBEXEC/current ;"* ]] || {
  echo 'The daemon ExecStart must use ~/.local/libexec/ocean-daemon/current.' >&2; exit 64;
}
STATE_DIR="$LIBEXEC/update"
LOCK="$LIBEXEC/.install-lock"
UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
mkdir -p "$STATE_DIR" "$UNIT_DIR"
mkdir "$LOCK" || { echo 'Another install owns the shared lock.' >&2; exit 75; }
trap 'rmdir "$LOCK"' EXIT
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
