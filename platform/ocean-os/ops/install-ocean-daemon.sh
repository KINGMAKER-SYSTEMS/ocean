#!/usr/bin/env bash
# Build reviewed main content, then transactionally install the supervised daemon.
# This intentionally restarts the named LaunchAgent. Coordinate an intake quiet
# window: the activity check is an observation, not an atomic intake drain.
set -euo pipefail
umask 077

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LABEL="dev.risingtides.ocean-daemon"
UPDATE_LABEL="dev.risingtides.ocean-daemon-update"
DOMAIN="gui/$(id -u)"
LIBEXEC="$HOME/.local/libexec/ocean-daemon"
PLIST_DST="$HOME/Library/LaunchAgents/$LABEL.plist"
UPDATE_PLIST_SRC="$REPO/deploy/$UPDATE_LABEL.plist"
UPDATE_PLIST_DST="$HOME/Library/LaunchAgents/$UPDATE_LABEL.plist"
UPDATE_SCRIPT_SRC="$REPO/ops/update-ocean-daemon.sh"
UPDATE_SCRIPT_DST="$LIBEXEC/update/update-ocean-daemon.sh"
UPDATE_HELPER_SRC="$REPO/packaging/npm/ocean-daemon-update-common.sh"
UPDATE_HELPER_DST="$LIBEXEC/update/ocean-daemon-update-common.sh"
COMMAND_LINK="$HOME/.local/bin/ocean-daemon"
# Only rustup's proxy directory: a direct toolchain bin would bypass the
# platform/ocean-os/rust-toolchain.toml pin.
export PATH="$HOME/.cargo/bin:/usr/local/bin:/opt/homebrew/bin:$PATH"
command -v python3 >/dev/null || { echo "FATAL: python3 is required for metadata validation." >&2; exit 69; }

# Stale refs, local main ahead of origin, and dirty source are not release inputs.
# Detached clean origin/main checkouts are supported.
git -C "$REPO" fetch origin main --quiet
SOURCE_SHA="$(git -C "$REPO" rev-parse HEAD)"
EXPECTED_REV="$(git -C "$REPO" rev-parse --short=12 HEAD)"
SOURCE_STATUS="$(git -C "$REPO" status --porcelain)"
if [[ "$SOURCE_SHA" != "$(git -C "$REPO" rev-parse origin/main)" ]] ||
   [[ -n "$SOURCE_STATUS" ]]; then
  echo "FATAL: deploy from a clean checkout at freshly fetched origin/main." >&2
  exit 64
fi

DEST_BIN="$LIBEXEC/ocean-daemon-$SOURCE_SHA"
mkdir -p "$LIBEXEC" "$(dirname "$PLIST_DST")" "$(dirname "$COMMAND_LINK")"
LOCK="$LIBEXEC/.install-lock"
if ! mkdir "$LOCK" 2>/dev/null; then
  echo "FATAL: another install owns $LOCK; do not remove a live install lock." >&2
  exit 75
fi
STAGE=""
REPLACE=0
PROMOTED=0
SERVICE_TOUCHED=0
UPDATE_TOUCHED=0
COMMITTED=0
PREVIOUS_LOADED=0
PREVIOUS_REV=""
PREVIOUS_TARGET=""
PREVIOUS_UPDATE_LOADED=0

# Only service-not-found proves absence; other observation errors fail closed.
job_absent() {
  local status=0
  launchctl print "$DOMAIN/$1" >/dev/null 2>&1 || status=$?
  case "$status" in
    113) return 0 ;;
    0) return 1 ;;
    *) echo "FATAL: cannot observe $1 (launchctl print: $status)." >&2; return 2 ;;
  esac
}

wait_unloaded() {
  local label="$1" attempt
  # Allow the daemon's 20-second graceful drain to finish.
  for ((attempt=0; attempt<=60; attempt++)); do
    if job_absent "$label"; then return 0; else
      [[ "$?" == 1 ]] || return 1
    fi
    [[ "$attempt" == 60 ]] || sleep 1
  done
  echo "FATAL: $label did not unload within 60 seconds." >&2
  return 1
}

bootstrap_unloaded() {
  local label="$1" plist="$2" attempt
  for ((attempt=0; attempt<=10; attempt++)); do
    job_absent "$label" || return 1
    if launchctl bootstrap "$DOMAIN" "$plist"; then return 0; fi
    [[ "$attempt" == 10 ]] || sleep 1
  done
  echo "FATAL: $label bootstrap failed after bounded retries." >&2
  return 1
}

# Never print response bodies: readiness can contain private diagnostic context.
ready_matches() {
  local revision="$1" attempt
  for attempt in $(seq 1 30); do
    if curl -fsS -m 2 http://127.0.0.1:4780/health > "$STAGE/health.json" 2>/dev/null &&
       curl -fsS -m 2 http://127.0.0.1:4780/ready > "$STAGE/ready.json" 2>/dev/null &&
       python3 - "$revision" "$STAGE/health.json" "$STAGE/ready.json" <<'PY'
import json, sys
try:
    health, ready = [json.load(open(path)) for path in sys.argv[2:]]
    # A limit that a provider set for the login (ready_again_at) is no fault of the build.
    valid = (health.get("ok") is True and
             (ready.get("ok") is True or isinstance(ready.get("ready_again_at"), int)) and
             all(value.get("rev") == sys.argv[1] for value in (health, ready)))
except (OSError, ValueError, AttributeError):
    valid = False
sys.exit(0 if valid else 1)
PY
    then
      return 0
    fi
    sleep 1
  done
  return 1
}

copy_path() {
  local source="$1" target="$2"
  if [[ -L "$source" ]]; then
    ln -s "$(readlink "$source")" "$target"
  else
    cp -p "$source" "$target"
  fi
}

snapshot_path() {
  local name="$1" path="$2"
  if [[ -e "$path" || -L "$path" ]]; then
    copy_path "$path" "$STAGE/$name"
  fi
}

publish_path() {
  local source="$1" path="$2" temporary="$2.install.$$"
  copy_path "$source" "$temporary" && mv -f "$temporary" "$path"
}

restore_path() {
  local name="$1" path="$2"
  if [[ -e "$STAGE/$name" || -L "$STAGE/$name" ]]; then
    publish_path "$STAGE/$name" "$path"
  else
    rm -f "$path"
  fi
}

rollback() {
  local failed=0
  echo "==> installation failed; restoring the previous release selection and configuration" >&2
  if [[ "$SERVICE_TOUCHED" == 1 ]]; then
    launchctl bootout "$DOMAIN/$LABEL" >/dev/null 2>&1 || true
    wait_unloaded "$LABEL" || failed=1
  fi
  if [[ "$REPLACE" == 1 ]]; then restore_path previous-binary "$DEST_BIN" || failed=1; fi
  restore_path previous-current "$LIBEXEC/current" || failed=1
  restore_path previous-launcher "$LIBEXEC/launch.sh" || failed=1
  restore_path previous-plist "$PLIST_DST" || failed=1
  restore_path previous-command "$COMMAND_LINK" || failed=1
  if [[ "$failed" == 0 && "$SERVICE_TOUCHED" == 1 && "$PREVIOUS_LOADED" == 1 ]]; then
    bootstrap_unloaded "$LABEL" "$PLIST_DST" &&
      ready_matches "$PREVIOUS_REV" || failed=1
  fi
  if [[ "$UPDATE_TOUCHED" == 1 ]]; then
    launchctl bootout "$DOMAIN/$UPDATE_LABEL" >/dev/null 2>&1 || true
    wait_unloaded "$UPDATE_LABEL" || failed=1
    restore_path previous-update-helper "$UPDATE_HELPER_DST" || failed=1
    restore_path previous-update-script "$UPDATE_SCRIPT_DST" || failed=1
    restore_path previous-update-plist "$UPDATE_PLIST_DST" || failed=1
    if [[ "$failed" == 0 && "$PREVIOUS_UPDATE_LOADED" == 1 ]]; then
      bootstrap_unloaded "$UPDATE_LABEL" "$UPDATE_PLIST_DST" &&
        launchctl print "$DOMAIN/$UPDATE_LABEL" >/dev/null 2>&1 || failed=1
    fi
  fi
  if [[ "$failed" == 0 ]]; then
    echo "==> previous installation restored; the install still failed" >&2
  else
    echo "FATAL: rollback could not prove recovery; backup retained at $STAGE" >&2
  fi
  return "$failed"
}

finish() {
  local status="$?" retain=0 path
  trap - EXIT INT TERM
  set +e
  if [[ "$status" != 0 && "$PROMOTED" == 1 && "$COMMITTED" == 0 ]]; then
    rollback || retain=1
  fi
  for path in "$DEST_BIN" "$LIBEXEC/current" "$LIBEXEC/launch.sh" "$PLIST_DST" "$COMMAND_LINK" \
              "$UPDATE_SCRIPT_DST" "$UPDATE_HELPER_DST" "$UPDATE_PLIST_DST"; do
    rm -f "$path.install.$$"
  done
  if [[ "$retain" == 0 && -n "$STAGE" ]]; then
    rm -rf "$STAGE"
  fi
  rmdir "$LOCK"
  exit "$status"
}
trap finish EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
STAGE="$(mktemp -d "$LIBEXEC/.install.XXXXXX")"

echo "==> building ocean-daemon $EXPECTED_REV (release, legacy-chromium, locked)"
(
  source "$UPDATE_HELPER_SRC"
  log() { echo "==> $*" >&2; }
  build_daemon "$REPO" "$SOURCE_SHA" "$STAGE/web-app"
)
BUILT_SHA="$(git -C "$REPO" rev-parse HEAD)"
BUILT_STATUS="$(git -C "$REPO" status --porcelain)"
if [[ "$SOURCE_SHA" != "$BUILT_SHA" ]] || [[ -n "$BUILT_STATUS" ]]; then
  echo "FATAL: source changed during the build; refusing publication." >&2
  exit 64
fi
BIN="$REPO/target/release/ocean-daemon"
[[ -x "$BIN" ]] || { echo "FATAL: build did not produce $BIN" >&2; exit 70; }
install -m 0755 "$BIN" "$STAGE/binary"
if [[ ! -e "$DEST_BIN" && ! -L "$DEST_BIN" ]]; then
  # Hard-link creation cannot overwrite an existing artifact, even on a race.
  ln "$STAGE/binary" "$DEST_BIN"
elif [[ -L "$DEST_BIN" || ! -f "$DEST_BIN" || ! -x "$DEST_BIN" ]]; then
  echo "FATAL: the artifact of this revision is not a program: $DEST_BIN" >&2
  exit 65
elif ! cmp -s "$STAGE/binary" "$DEST_BIN"; then
  # The same commit gives another program with the web app than without it.
  if [[ "$("$DEST_BIN" --version 2>/dev/null)" != "ocean-daemon $EXPECTED_REV" ]]; then
    echo "FATAL: the artifact of this revision is another program: $DEST_BIN" >&2
    exit 65
  elif [[ -d "$STAGE/web-app" ]]; then
    REPLACE=1
  else
    echo "==> keeping the program of this commit that is installed already: this build has no web app" >&2
  fi
fi
install -m 0755 "$REPO/deploy/ocean-daemon.sh" "$STAGE/launcher"
# Escape replacement metacharacters in an operator home path.
RENDER_HOME="${HOME//\\/\\\\}"
RENDER_HOME="${RENDER_HOME//&/\\&}"
RENDER_HOME="${RENDER_HOME//|/\\|}"
sed "s|__OCEAN_HOME__|$RENDER_HOME|g" "$REPO/deploy/$LABEL.plist" > "$STAGE/plist"
plutil -lint "$STAGE/plist"
if grep -q "__OCEAN_HOME__" "$STAGE/plist"; then
  echo "FATAL: plist contains unexpanded placeholders." >&2
  exit 70
fi

# --- Updater LaunchAgent (#631) -----------------------------------------------
# The tracked ops/update-ocean-daemon.sh has documented this label since #499
# without any shipped plist: operators hand-wrote it (or never did), and the
# daemon drifted 92 commits behind main on one machine. The agent runs the
# INSTALLED COPY of the updater — never a dev checkout (same isolation as
# launch.sh) — and its source lives in a standalone clone, not a worktree.
[[ -f "$UPDATE_PLIST_SRC" && -f "$UPDATE_SCRIPT_SRC" && -f "$UPDATE_HELPER_SRC" ]] || {
  echo "FATAL: updater template, script, or helper missing from the checkout." >&2
  exit 70
}
sed "s|__OCEAN_HOME__|$RENDER_HOME|g" "$UPDATE_PLIST_SRC" > "$STAGE/update-plist"
plutil -lint "$STAGE/update-plist"
if grep -q "__OCEAN_HOME__" "$STAGE/update-plist"; then
  echo "FATAL: updater plist contains unexpanded placeholders." >&2
  exit 70
fi
# The updater writes its state under this directory at run time.
mkdir -p "$LIBEXEC/update"
install -m 0755 "$UPDATE_SCRIPT_SRC" "$STAGE/update-script"
install -m 0644 "$UPDATE_HELPER_SRC" "$STAGE/update-helper"
# Replace any version that this repository knows, but never a local change.
if [[ -f "$UPDATE_SCRIPT_DST" ]] &&
   ! git -C "$REPO" cat-file -e "$(git -C "$REPO" hash-object --no-filters -- "$UPDATE_SCRIPT_DST")" 2>/dev/null; then
  echo "FATAL: refusing to overwrite a locally modified $UPDATE_SCRIPT_DST" >&2
  exit 65
fi

# Respect persistent operator disablement before changing selection or stopping
# a loaded job. Neither successful install nor recovery writes that override.
launchctl print-disabled "$DOMAIN" > "$STAGE/disabled"
python3 - "$STAGE/disabled" "$LABEL" <<'PY'
import pathlib, re, sys
text = pathlib.Path(sys.argv[1]).read_text()
target = '"' + re.escape(sys.argv[2]) + '"'
# launchctl spells the override true/false on older macOS, enabled/disabled on newer.
match = re.search(r'^\s*' + target + r'\s*=>\s*(true|false|enabled|disabled)\s*[,;]?\s*$', text, re.M)
if not re.search(r"disabled services\s*=\s*\{", text) or (re.search(target, text) and not match):
    print("FATAL: cannot establish the prior supervision override.", file=sys.stderr)
    sys.exit(70)
if match and match[1] in ("true", "disabled"):
    print("FATAL: the named daemon is operator-disabled; preserve that override.", file=sys.stderr)
    sys.exit(75)
PY
if job_absent "$UPDATE_LABEL"; then
  :
else
  [[ "$?" == 1 ]] || exit 70
  PREVIOUS_UPDATE_LOADED=1
  [[ -f "$UPDATE_SCRIPT_DST" && -f "$UPDATE_PLIST_DST" ]] || {
    echo "FATAL: loaded updater agent has no complete recoverable installation." >&2
    exit 70
  }
fi

if [[ "$REPLACE" == 1 ]]; then snapshot_path previous-binary "$DEST_BIN"; fi
snapshot_path previous-current "$LIBEXEC/current"
snapshot_path previous-launcher "$LIBEXEC/launch.sh"
snapshot_path previous-plist "$PLIST_DST"
snapshot_path previous-command "$COMMAND_LINK"
snapshot_path previous-update-helper "$UPDATE_HELPER_DST"
snapshot_path previous-update-script "$UPDATE_SCRIPT_DST"
snapshot_path previous-update-plist "$UPDATE_PLIST_DST"
if [[ -L "$LIBEXEC/current" ]]; then
  PREVIOUS_TARGET="$(readlink "$LIBEXEC/current")"
  [[ "$PREVIOUS_TARGET" == /* ]] || PREVIOUS_TARGET="$LIBEXEC/$PREVIOUS_TARGET"
fi
if job_absent "$LABEL"; then
  if curl -fsS -m 2 http://127.0.0.1:4780/health >/dev/null 2>&1; then
    echo "FATAL: a daemon is serving outside the named LaunchAgent; reconcile ownership first." >&2
    exit 75
  fi
else
  [[ "$?" == 1 ]] || exit 70
  PREVIOUS_LOADED=1
  if [[ ! -L "$LIBEXEC/current" || ! -x "$LIBEXEC/current" ||
        ! -f "$LIBEXEC/launch.sh" || ! -f "$PLIST_DST" ]]; then
    echo "FATAL: loaded service has no complete recoverable installation." >&2
    exit 70
  fi
  # Observe execution plus queued/permission-waiting intake just before promotion.
  # Operators must keep intake quiet across this snapshot.
  curl -fsS -m 2 http://127.0.0.1:4780/metrics > "$STAGE/metrics"
  curl -fsS -m 2 http://127.0.0.1:4780/v1/requests > "$STAGE/requests.json"
  curl -fsS -m 2 http://127.0.0.1:4780/health > "$STAGE/previous-health.json"
  PREVIOUS_REV="$(python3 - "$STAGE" <<'PY'
import json, pathlib, sys
try:
    directory = pathlib.Path(sys.argv[1])
    metrics = [line.split() for line in (directory / "metrics").read_text().splitlines()]
    gauges = [float(parts[1]) for parts in metrics
              if len(parts) == 2 and parts[0] == "ocean_turns_in_flight"]
    requests = json.loads((directory / "requests.json").read_text())
    health = json.loads((directory / "previous-health.json").read_text())
    terminal = {"cancelled", "completed", "errored"}
    valid = (gauges == [0.0] and requests.get("ok") is True
             and isinstance(requests.get("requests"), list)
             and all(item.get("state") in terminal for item in requests["requests"])
             and health.get("ok") is True and isinstance(health.get("rev"), str)
             and bool(health["rev"]))
    if not valid:
        raise ValueError()
    print(health["rev"])
except (OSError, ValueError, KeyError, AttributeError, TypeError):
    print("FATAL: activity/provenance preflight failed; preserve the current daemon.", file=sys.stderr)
    sys.exit(75)
PY
)"
fi

echo "==> promoting $DEST_BIN; intake must remain quiet until restart completes"
ln -s "$DEST_BIN" "$STAGE/current"
ln -s "$LIBEXEC/current" "$STAGE/command"
PROMOTED=1
SERVICE_TOUCHED=1
launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
wait_unloaded "$LABEL" || exit 75
if [[ "$REPLACE" == 1 ]]; then publish_path "$STAGE/binary" "$DEST_BIN"; fi
publish_path "$STAGE/current" "$LIBEXEC/current"
publish_path "$STAGE/launcher" "$LIBEXEC/launch.sh"
publish_path "$STAGE/plist" "$PLIST_DST"
publish_path "$STAGE/command" "$COMMAND_LINK"
bootstrap_unloaded "$LABEL" "$PLIST_DST" || exit 70
if ! ready_matches "$EXPECTED_REV"; then
  echo "FATAL: expected revision $EXPECTED_REV was not healthy and ready after bounded polling." >&2
  exit 70
fi

# --- 6. Load the updater LaunchAgent (#631) ----------------------------------
# Only after daemon readiness is verified. RunAtLoad is false, so the first
# updater run is a full interval away, never immediate.
echo "==> installing the daemon updater agent ($UPDATE_LABEL)"
UPDATE_TOUCHED=1
launchctl bootout "$DOMAIN/$UPDATE_LABEL" 2>/dev/null || true
wait_unloaded "$UPDATE_LABEL" || exit 75
publish_path "$STAGE/update-helper" "$UPDATE_HELPER_DST"
publish_path "$STAGE/update-script" "$UPDATE_SCRIPT_DST"
publish_path "$STAGE/update-plist" "$UPDATE_PLIST_DST"
bootstrap_unloaded "$UPDATE_LABEL" "$UPDATE_PLIST_DST" || exit 70
if ! launchctl print "$DOMAIN/$UPDATE_LABEL" >/dev/null 2>&1; then
  echo "FATAL: updater agent is not loaded after bootstrap." >&2
  exit 70
fi

COMMITTED=1
echo "==> installed and ready: $DEST_BIN"
echo "==> updater agent installed: every 600s from $UPDATE_SCRIPT_DST"
# Retire artifacts only after proven promotion. Preserve both selected and
# previous working artifacts, even if the latter is outside the newest three.
ls -t "$LIBEXEC"/ocean-daemon-* 2>/dev/null | tail -n +4 | while IFS= read -r old; do
  if [[ "$old" != "$DEST_BIN" && ! "$old" -ef "$PREVIOUS_TARGET" ]]; then
    rm -f "$old" || echo "WARN: could not retire $old; installed service remains ready." >&2
  fi
done
