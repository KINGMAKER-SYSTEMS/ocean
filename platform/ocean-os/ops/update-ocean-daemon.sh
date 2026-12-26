#!/usr/bin/env bash
# Keep the supervised Ocean daemon current with reviewed main (#499).
#
# Runs from launchd or a systemd --user timer.
# Each run is idempotent and fails closed: no new version is installed unless main
# is ahead of the installed revision AND its required checks are green AND a
# release binary actually builds AND the daemon is idle (or fully unreachable). A failed build or
# promotion rejects that sha. A failed promotion also attempts verified rollback.
# A finished build waits up to a day for an idle daemon; a newer main does not replace it.
# A dead daemon is restarted on the installed version when no new one can be built.
#
# Install layout (shared with ops/install-ocean-daemon.sh):
#   ~/.local/libexec/ocean-daemon/ocean-daemon-<full-sha>   immutable artifacts
#   ~/.local/libexec/ocean-daemon/current                    -> artifact
#   ~/.local/libexec/ocean-daemon/launch.sh                  exec's current
#   ~/.local/libexec/ocean-daemon/update/state.json          last update result
#   ~/.local/libexec/ocean-daemon/update/pending             last finished build, until it is installed or dropped
#   ~/.local/libexec/ocean-daemon/update/log                 rolling updater log
set -euo pipefail
umask 077

LABEL="dev.risingtides.ocean-daemon"
DOMAIN="gui/$(id -u)"
LIBEXEC="$HOME/.local/libexec/ocean-daemon"
PLIST_DST="$HOME/Library/LaunchAgents/$LABEL.plist"
STATE_DIR="$LIBEXEC/update"
STATUS="$STATE_DIR/state.json"
PENDING="$STATE_DIR/pending"
WEB="$STATE_DIR/web-app"
LOG="$STATE_DIR/log"
# The SAME lock ops/install-ocean-daemon.sh holds. Both entry points promote,
# restart, roll back and retire the same `current` selection, so they must be
# one transaction: a hand-run installer during an update run is refused (and
# vice versa) instead of interleaving promotion with a stale rollback.
LOCK="$LIBEXEC/.install-lock"
# Serialises checkout, checks and artifact preparation, then releases before idle.
RUN_LOCK="$STATE_DIR/.lock"
REPO="${OCEAN_UPDATE_REPO:-$HOME/.local/share/ocean-daemon/src}"   # private source checkout, never the daemon's cwd
SOURCE_URL="${OCEAN_UPDATE_ORIGIN:-https://github.com/KINGMAKER-SYSTEMS/ocean.git}"
# Optional: `owner/repo` for the GitHub status API. Defaults from the origin URL.
# A token is never required for public repositories; set GITHUB_TOKEN in the
# plist EnvironmentVariables block for a private fork.
MIN_AGE="${OCEAN_UPDATE_MIN_AGE:-21600}"              # seconds after an update before the next build
MIN_FREE_KB=$((10 * 1024 * 1024))                     # free space a build needs
IDLE_MAX_WAIT="${OCEAN_UPDATE_IDLE_MAX_WAIT:-900}"    # seconds to wait for idle: the floor drains a host 15 min at most
HEALTH_TIMEOUT="${OCEAN_UPDATE_HEALTH_TIMEOUT:-60}"    # seconds to come up healthy
GUARD_TIMEOUT="${OCEAN_UPDATE_GUARD_TIMEOUT:-150}"     # longer than the delete guard's own self-test limit
UNLOAD_TIMEOUT="${OCEAN_UPDATE_UNLOAD_TIMEOUT:-60}"    # allow graceful daemon drain
BOOTSTRAP_TIMEOUT="${OCEAN_UPDATE_BOOTSTRAP_TIMEOUT:-10}"
KEEP="${OCEAN_UPDATE_KEEP:-4}"                        # artifacts retained per install
export PATH="$HOME/.cargo/bin:/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin:$PATH"
command -v curl >/dev/null || { echo "FATAL: curl is required." >&2; exit 69; }
command -v python3 >/dev/null || { echo "FATAL: python3 is required." >&2; exit 69; }

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
HELPER="$SCRIPT_DIR/ocean-daemon-update-common.sh"
if [[ "${SCRIPT_DIR##*/}" == ops ]]; then
  HELPER="$SCRIPT_DIR/../packaging/npm/ocean-daemon-update-common.sh"
fi
if [[ ! -f "$HELPER" || ! -r "$HELPER" ]]; then
  echo "FATAL: daemon updater helper missing or unreadable: $HELPER" >&2
  exit 69
fi
source "$HELPER"
# curl: connection refused, empty reply, reset. Nothing serves the address.
DEAD="7 52 56"
# A timeout (28) can also be an overloaded daemon in the middle of a turn. It may
# get a new version, or a restart when main is installed already, but it is left
# alone while a newer main cannot be built.
UNREACHABLE="$DEAD 28"

mkdir -p "$STATE_DIR"
if ! take_lock "$RUN_LOCK"; then
  # launchd will not overlap a run with itself, but a hand-run must not race it.
  echo "SKIP: another update run owns $RUN_LOCK" >&2
  exit 75
fi
trap 'release_lock "$RUN_LOCK" 2>/dev/null || true' EXIT
log() { printf '%s %s\n' "$(date '+%Y-%m-%dT%H:%M:%S%z')" "$*" | tee -a "$LOG" >&2; }

# Every terminal outcome is recorded so operators can read what happened
# without the log: `installed_sha`, `target_sha`, `result` and `reason`.
# `web_app` says whether the last build has the web app inside.
WEB_APP=""
record() {
  local result="$1" reason="$2" installed="${3:-}" target="${4:-}"
  python3 - "$STATUS" "$result" "$reason" "$installed" "$target" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$WEB_APP" <<'PY'
import json, pathlib, sys, tempfile
status, result, reason, installed, target, now, web_app = sys.argv[1:]
path = pathlib.Path(status)
previous = {}
try:
    previous = json.loads(path.read_text())
except (OSError, ValueError):
    pass
installed = installed or previous.get("installed_sha", "")
target = target or previous.get("target_sha", "")
state = {
    "result": result,
    "reason": " ".join(reason.split()),
    "checked_at": now,
    "installed_sha": installed,
    "target_sha": target,
    "installed_rev": installed[:12],
    "target_rev": target[:12],
    "updated_at": now if result in {"installed", "recovered"} else previous.get("updated_at"),
    "web_app": web_app == "true" if web_app else previous.get("web_app", False),
}
with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as handle:
    tmp = pathlib.Path(handle.name)
    try:
        json.dump(state, handle, indent=2)
        handle.write("\n")
        handle.close()
        tmp.replace(path)
    finally:
        tmp.unlink(missing_ok=True)
PY
}

installed_sha() {
  # The artifact name IS the full sha it was built from.
  local target
  target="$(readlink "$LIBEXEC/current" 2>/dev/null || true)"
  [[ -n "$target" ]] || return 1
  [[ "$target" == /* ]] || target="$LIBEXEC/$target"
  basename "$target" | sed -n 's/^ocean-daemon-\([0-9a-f]\{40\}\)$/\1/p'
}

# The first address that the daemon's own service sets, if any.
service_bind() {
  if [[ "$SERVICE_MANAGER" == launchd ]]; then
    plutil -extract EnvironmentVariables.OCEAN_BIND raw -o - "$PLIST_DST"
  else
    # systemd prints an assignment with brackets, so any IPv6 address, in quotes.
    systemctl --user show -p Environment --value "$SYSTEMD_UNIT" |
      sed -nE 's/(^|.* )"?OCEAN_BIND=([^" ]*).*/\2/p'
  fi 2>/dev/null | cut -d, -f1
}

endpoint_matches() {
  local endpoint="$1" rev="$2" deadline="$3" remaining
  remaining=$((deadline - SECONDS))
  (( remaining > 0 )) || return 1
  (( remaining <= 3 )) || remaining=3
  # Readiness can return HTTP 200 with ok=false. Only a limit that a provider set for
  # the login says when it is over (ready_again_at): that is no fault of the build, and
  # no build can end it. Keep response bodies out of logs.
  curl -fsS -m "$remaining" "http://$BIND/$endpoint" 2>/dev/null |
    python3 -c '
import json, sys
try:
    body = json.load(sys.stdin)
except ValueError:
    sys.exit(1)
valid = isinstance(body, dict) and body.get("rev") == sys.argv[1] and (
    body.get("ok") is True or isinstance(body.get("ready_again_at"), int))
sys.exit(0 if valid else 1)
' "$rev"
}

wait_healthy() {
  local rev="$1" timeout="$2" deadline
  deadline=$((SECONDS + timeout))
  while (( SECONDS < deadline )); do
    if endpoint_matches health "$rev" "$deadline" && endpoint_matches ready "$rev" "$deadline"; then
      return 0
    fi
    (( SECONDS < deadline )) || break
    sleep 1
  done
  return 1
}

wait_for_idle() {
  start_idle_deadline || return 1
  idle wait
}

dead() {
  local status=0 UNREACHABLE="$DEAD"
  { start_idle_deadline && idle recheck; } || status=$?
  (( status == 4 ))
}

select_target() {
  TARGET="$1"
  TARGET_REV="${TARGET:0:12}"
  DEST_BIN="$LIBEXEC/ocean-daemon-$TARGET"
}

skip_target() {
  log "SKIP: $TARGET_REV ($1)"
  record skip "$1" "$(installed_sha || true)" "$TARGET"
  [[ "$1" != checks-unknown ]] || exit 75 # like a failed fetch
  exit 0
}

main_contains() {
  git -C "$REPO" merge-base --is-ancestor "$1" refs/remotes/origin/main 2>/dev/null
}

# Prints the finished build that an earlier run could not install in the last day.
# It passed every check then, so only what can change since is checked again.
waiting_build() {
  local sha
  [[ -n "$(find "$PENDING" -mtime -1 2>/dev/null)" ]] || return 1
  sha="$(<"$PENDING")"
  [[ "$sha" =~ ^[0-9a-f]{40}$ && -x "$LIBEXEC/ocean-daemon-$sha" &&
     ! -f "$STATE_DIR/rejected/$sha" ]] && main_contains "$sha" || return 1
  # Somebody may have installed a newer version by hand.
  ! git -C "$REPO" merge-base --is-ancestor "$sha" "$INSTALLED" 2>/dev/null || return 1
  echo "$sha"
}

updated_recently() {
  python3 - "$STATUS" "$MIN_AGE" <<'PY'
import calendar, json, sys, time
try:
    with open(sys.argv[1]) as handle:
        updated = time.strptime(json.load(handle)["updated_at"], "%Y-%m-%dT%H:%M:%SZ")
except (OSError, ValueError, KeyError, TypeError):
    sys.exit(1)
sys.exit(0 if 0 <= time.time() - calendar.timegm(updated) < int(sys.argv[2]) else 1)
PY
}

disk_low() {
  local free_kb
  free_kb="$(df -Pk "$REPO" | awk 'NR == 2 { print $4 }')"
  (( free_kb < MIN_FREE_KB ))
}

if ! detect_supervisor; then
  record error "supervisor-unavailable-or-ambiguous"
  exit 69
fi
# A daemon that listens elsewhere must not look dead.
BIND="${OCEAN_UPDATE_BIND:-$(service_bind || true)}"
BIND="${BIND:-127.0.0.1:4780}"

# --- 0. Is there anything to do? ---------------------------------------------
INSTALLED="$(installed_sha || true)"
if [[ -z "$INSTALLED" ]]; then
  log "FATAL: no installed daemon under $LIBEXEC (run ops/install-ocean-daemon.sh)"
  record error "no-installed-daemon" "" ""
  exit 64
fi

if [[ -e "$REPO" && ! -d "$REPO" ]]; then
  log "FATAL: $REPO exists but is not a directory"
  record error "checkout-not-a-directory" "$INSTALLED" ""
  exit 64
fi
if [[ -d "$REPO" && ! -e "$REPO/.git" ]]; then
  # A linked worktree keeps `.git` as a FILE; `-d` would miss it, and blindly
  # removing the path would destroy someone's checkout (root contract: preserve
  # dirty checkouts). Refuse anything that is not a recognisable checkout.
  if git -C "$REPO" rev-parse --git-common-dir >/dev/null 2>&1; then
    log "FATAL: $REPO is a linked git worktree, which this updater does not manage; point OCEAN_UPDATE_REPO at a standalone clone"
    record error "checkout-is-worktree" "$INSTALLED" ""
  else
    log "FATAL: $REPO exists and is not a git checkout; refusing to delete it. Remove or relocate it, or set OCEAN_UPDATE_REPO"
    record error "checkout-not-a-repository" "$INSTALLED" ""
  fi
  exit 64
fi
if [[ ! -e "$REPO" ]]; then
  log "==> cloning $SOURCE_URL into $REPO"
  mkdir -p "$(dirname "$REPO")"
  git clone --quiet "$SOURCE_URL" "$REPO" 2>/dev/null || { record error "clone-failed" "$INSTALLED" ""; exit 70; }
fi
if ! git -C "$REPO" rev-parse --is-inside-work-tree >/dev/null 2>&1 &&
   ! git -C "$REPO" rev-parse --is-bare-repository >/dev/null 2>&1; then
  log "FATAL: $REPO is not a usable git checkout"
  record error "checkout-not-a-repository" "$INSTALLED" ""
  exit 64
fi
if ! git -C "$REPO" fetch --quiet origin main 2>/dev/null; then
  log "SKIP: fetch failed (offline?)"
  record skip "fetch-failed" "$INSTALLED" ""
  exit 75
fi
MAIN="$(git -C "$REPO" rev-parse origin/main)"
WAITING="$(waiting_build)" || rm -f "$PENDING"
if [[ "$MAIN" == "$INSTALLED" ]] &&
   wait_healthy "${INSTALLED:0:12}" 3; then
  record current "main-equals-installed" "$INSTALLED" "$MAIN"
  exit 0
fi

select_target "${WAITING:-$MAIN}"
[[ -z "$WAITING" ]] || log "==> $TARGET_REV is built already and waits for an idle daemon"
HOLD="" # why main is not built now

# A dead daemon already on main needs recovery, not another build.
if [[ -z "$WAITING" && "$MAIN" != "$INSTALLED" ]]; then
# One update in MIN_AGE seconds is enough, unless the daemon is dead: main may hold the fix.
if updated_recently && ! dead; then skip_target updated-recently; fi
# --- 1. Did main's required checks pass? --------------------------------------
# Derive `owner/repo` from the origin URL. Pure bash: BSD sed cannot do the
# non-greedy split, and a greedy capture would leave `.git` on the slug.
if [[ -n "${OCEAN_UPDATE_GITHUB_REPO:-}" ]]; then
  SLUG="$OCEAN_UPDATE_GITHUB_REPO"
else
  SLUG="${SOURCE_URL%/}"
  SLUG="${SLUG%.git}"
  SLUG="${SLUG#*github.com}"   # bash `${var#*github.com}` is a glob: `[/:]` below is a bracket class
  SLUG="${SLUG#[/:]}"
fi
api() {
  local path="$1"
  if [[ -n "${GITHUB_TOKEN:-}" ]]; then
    curl -fsS -m 15 -H "Authorization: Bearer $GITHUB_TOKEN" -H "Accept: application/vnd.github+json" "https://api.github.com/repos/$SLUG/$path" 2>/dev/null
  else
    curl -fsS -m 15 -H "Accept: application/vnd.github+json" "https://api.github.com/repos/$SLUG/$path" 2>/dev/null
  fi
}
# The API response goes to a file, not a pipe: a `python3 - <<'PY'` heredoc
# REPLACES stdin, so `api | python3 -` would read EOF and always report unknown.
CHECKS_JSON="$STATE_DIR/checks-$TARGET_REV.json"
CHECK_STATE=unknown
if api "commits/$TARGET/check-runs?per_page=100" > "$CHECKS_JSON"; then
  CHECK_STATE="$(python3 - "$CHECKS_JSON" <<'PY'
import json, sys
try:
    with open(sys.argv[1]) as handle:
        data = json.load(handle)
    runs = data["check_runs"]
except (OSError, ValueError, KeyError, TypeError):
    print("unknown"); sys.exit(0)
if not isinstance(runs, list) or any(not isinstance(run, dict) for run in runs):
    print("unknown"); sys.exit(0)
required = ("Build Ocean", "Build Surface")
reported = [run.get("name") for run in runs]
if any(name not in reported for name in required):
    print("pending"); sys.exit(0)
if any(run.get("status") != "completed" for run in runs):
    print("pending"); sys.exit(0)
# CI skips the jobs a change cannot affect. The required two always run and answer for them.
for run in runs:
    allowed = ("success",) if run.get("name") in required else ("success", "skipped", "neutral")
    if run.get("conclusion") not in allowed:
        print("failed"); sys.exit(0)
print("green")
PY
)"
else
  rm -f "$CHECKS_JSON"
fi
[[ "$CHECK_STATE" == green ]] || HOLD="checks-$CHECK_STATE"

# A sha whose build or first boot previously failed is never retried while it
# stays main: a broken main should not crash-loop the updater into a rebuild
# every 10 minutes. Fixing main produces a new sha, which IS picked up.
if [[ -z "$HOLD" && -f "$STATE_DIR/rejected/$TARGET" ]]; then HOLD=sha-rejected; fi
# A full disk fails a good build, which would then never be retried either.
if [[ -z "$HOLD" ]] && disk_low; then HOLD=disk-low; fi

if [[ -n "$HOLD" ]]; then
  # Only a dead daemon is restarted now, on the installed version.
  UNREACHABLE="$DEAD"
  dead || skip_target "$HOLD"
elif [[ -x "$DEST_BIN" ]]; then
  # A new build may differ, for example in the web app, but cannot replace this one.
  log "==> $TARGET_REV is built already"
  echo "$TARGET" > "$PENDING"
else
# --- 2. Build a release binary from main --------------------------------------
BUILD_LOG="$STATE_DIR/build-$TARGET_REV.log"
log "==> building $TARGET_REV (release, legacy-chromium, locked)"

# Only clean, exact main content is a release input (same prerequisite as
# ops/install-ocean-daemon.sh). Every step must `exit` explicitly: the subshell
# runs inside `if ! ( ... )`, which DISABLES errexit for the whole body, so
# `set -e` would let a failed checkout or a dirty tree fall through to cargo.
# Preparing and building are separate phases so a clean tree is proven BEFORE
# any compilation starts, and a preparation failure is never a sha rejection.
prepare_build() (
  set +e
  cd "$REPO/platform/ocean-os" || exit 11
  git -C "$REPO" checkout --quiet --detach "$TARGET" || exit 12
  [[ -z "$(git -C "$REPO" status --porcelain)" ]] || { echo "checkout is not clean after detach to $TARGET" >&2; exit 13; }
  [[ "$(git -C "$REPO" rev-parse HEAD)" == "$TARGET" ]] || { echo "HEAD is not $TARGET after checkout" >&2; exit 14; }
  exit 0
)
PREP_CODE_FILE="$STATE_DIR/.prep-status.$$"
rm -f "$PREP_CODE_FILE"
# The status is read from a file: inside `if ! var=$(...)` the `$?` of the
# command substitution is not observable after the `if`.
PREP_STATUS="$(prepare_build 2>&1)" || { echo "$?" > "$PREP_CODE_FILE"; }
if [[ -s "$PREP_CODE_FILE" ]]; then
  PREP_CODE="$(cat "$PREP_CODE_FILE")"; rm -f "$PREP_CODE_FILE"
  printf '%s\n' "$PREP_STATUS" | sed 's/^/    /' | log
  log "ERROR: build preparation failed (code $PREP_CODE); previous binary keeps running"
  record error "build-preparation-failed" "$INSTALLED" "$TARGET"
  exit 70
fi

# Compile the prepared tree. Failures here are properties of the sha itself.
BUILD_STATUS=0
build_daemon "$REPO/platform/ocean-os" "$TARGET" "$WEB" > "$BUILD_LOG" 2>&1 || BUILD_STATUS=$?
WEB_APP=false
[[ ! -d "$WEB" ]] || WEB_APP=true
rm -rf "$WEB"
if (( BUILD_STATUS != 0 )); then
  tail -n 30 "$BUILD_LOG" | sed 's/^/    /' | log
  mkdir -p "$STATE_DIR/rejected"; touch "$STATE_DIR/rejected/$TARGET"
  record error "build-failed" "$INSTALLED" "$TARGET"
  log "ERROR: build of $TARGET_REV failed; previous binary keeps running; sha rejected"
  exit 70
fi
# The tree may not have changed under the build: the artifact must be main itself.
if [[ -n "$(git -C "$REPO" status --porcelain)" ||
       "$(git -C "$REPO" rev-parse HEAD)" != "$TARGET" ]]; then
  mkdir -p "$STATE_DIR/rejected"; touch "$STATE_DIR/rejected/$TARGET"
  record error "build-source-changed" "$INSTALLED" "$TARGET"
  log "ERROR: checkout changed during the build of $TARGET_REV; sha rejected"
  exit 70
fi
BIN="$REPO/platform/ocean-os/target/release/ocean-daemon"
if [[ ! -x "$BIN" ]]; then
  mkdir -p "$STATE_DIR/rejected"; touch "$STATE_DIR/rejected/$TARGET"
  record error "build-produced-no-binary" "$INSTALLED" "$TARGET"
  exit 70
fi
# The binary stamps its own short rev from git HEAD at build time; prove the
# artifact really is the reviewed sha before trusting the build.
# `ocean-daemon --version` prints `ocean-daemon <rev>` and exits before any
# startup work. The isolated environment (fresh HOME/config/database, an
# unusable loopback port, `OCEAN_UNSUPERVISED=1`, a hard timeout) stays as a
# guard in case a binary ever boots instead. `-dirty` is kept in the capture
# so a dirty build can never match by its first 12 hex digits.
built_rev() {
  local probe_home="$STATE_DIR/probe-home"
  rm -rf "$probe_home"; mkdir -p "$probe_home"
  # `timeout` goes outside `env -i`: on stock macOS it is the shell function from the common helper, and
  # `env` can only run programs, so `env ... timeout` found nothing and every build was rejected.
  ( cd "$probe_home" && timeout 20 env -i PATH="$PATH" HOME="$probe_home" OCEAN_UNSUPERVISED=1 \
      OCEAN_BIND=127.0.0.1:1 OCEAN_ALLOW_REPO_CWD=1 \
      "$BIN" --version 2>/dev/null ) | grep -oE '[0-9a-f]{12}(-dirty)?' | head -1 || true
  rm -rf "$probe_home"
}
BUILT_REV="$(built_rev)"
if [[ "$BUILT_REV" != "$TARGET_REV" ]]; then
  mkdir -p "$STATE_DIR/rejected"; touch "$STATE_DIR/rejected/$TARGET"
  record error "build-rev-mismatch" "$INSTALLED" "$TARGET"
  log "ERROR: built binary reports rev '$BUILT_REV', expected $TARGET_REV; sha rejected"
  exit 70
fi

# --- 3. Publish the artifact (keep the previous binaries) -------------------
if ! publish_artifact "$BIN" "$DEST_BIN"; then
  log "SKIP: an artifact for $TARGET_REV already exists with different content; leaving it alone"
  record skip "artifact-collision" "$INSTALLED" "$TARGET"
  exit 65
fi
echo "$TARGET" > "$PENDING"
record built "built $TARGET_REV; waiting for idle" "$INSTALLED" "$TARGET"
fi
fi
release_lock "$RUN_LOCK"
trap - EXIT

# --- 4. Wait for the daemon to go idle (bounded) ------------------------------
WAIT_STATUS=0
wait_for_idle || WAIT_STATUS=$?
case "$WAIT_STATUS" in
  0|4) ;; # idle, or all activity/health endpoints unreachable
  *)
    log "SKIP: daemon not verified idle after ${IDLE_MAX_WAIT}s; will retry next run"
    record skip "busy-after-wait" "$(installed_sha || true)" "$TARGET"
    exit 0
    ;;
esac

# --- 5. Flip current, restart, health-check, roll back on failure --------------
PREVIOUS="$INSTALLED"
PREVIOUS_BIN="$LIBEXEC/ocean-daemon-$PREVIOUS"

# From here on `current` and the supervised service change, so hold the same
# installation lock the installer holds. It is taken only now: a build or an
# idle wait can last half an hour and must not block a hand-run install.
# Under this lock the selection is re-read: a completed installer may already
# have promoted a different revision, which must never be rolled back.
if ! take_lock "$LOCK"; then
  log "SKIP: another install owns $LOCK; will retry next run"
  record skip "install-lock-busy" "$INSTALLED" "$TARGET"
  exit 75
fi
trap 'release_lock "$LOCK" 2>/dev/null || true' EXIT
INSTALLED="$(installed_sha || true)"
if [[ -z "$INSTALLED" ]]; then
  log "FATAL: no installed daemon under $LIBEXEC"
  record error "no-installed-daemon" "" "$TARGET"
  exit 64
fi
if [[ "$INSTALLED" != "$PREVIOUS" ]]; then
  log "SKIP: selection moved to ${INSTALLED:0:12} during this run; will re-evaluate next run"
  record skip "selection-changed-during-run" "$INSTALLED" "$TARGET"
  exit 0
fi
if [[ ! -x "$PREVIOUS_BIN" ]]; then
  log "FATAL: current selection points at a missing artifact; refusing to flip"
  record error "previous-artifact-missing" "$INSTALLED" "$TARGET"
  exit 70
fi

if ! service_enabled; then
  log "SKIP: daemon label disabled or override unknown; refusing to restart"
  record skip "label-disabled-or-unknown" "$INSTALLED" "$TARGET"
  exit 75
fi
if [[ "$SERVICE_MANAGER" == launchd ]]; then
  if [[ ! -f "$PLIST_DST" ]]; then
    log "FATAL: installed LaunchAgent plist missing; run ops/install-ocean-daemon.sh"
    record error "installed-plist-missing" "$INSTALLED" "$TARGET"
    exit 70
  fi
  JOB_STATUS=0
  timeout "$UNLOAD_TIMEOUT" launchctl print "$DOMAIN/$LABEL" >/dev/null 2>&1 || JOB_STATUS=$?
  if (( JOB_STATUS != 0 && JOB_STATUS != 113 )); then
    log "FATAL: cannot confirm $LABEL loaded in launchd; run ops/install-ocean-daemon.sh"
    record error "job-not-loaded" "$INSTALLED" "$TARGET"
    exit 70
  fi

fi

# Intake may have changed while acquiring the shared lock. Do not wait here:
# preserve the selection and let a later scheduled run retry.
RECHECK_STATUS=0
idle recheck || RECHECK_STATUS=$?
if (( RECHECK_STATUS != 0 && RECHECK_STATUS != 4 )); then
  log "SKIP: daemon not verified idle under install lock; will retry next run"
  record skip "busy-at-promotion" "$INSTALLED" "$TARGET"
  exit 0
fi
if [[ -n "$HOLD" ]]; then
  [[ "$RECHECK_STATUS" == 4 ]] || skip_target "$HOLD" # it came back by itself
  select_target "$INSTALLED"
fi
if [[ "$TARGET" != "$INSTALLED" ]]; then
  [[ ! -f "$STATE_DIR/rejected/$TARGET" ]] || skip_target sha-rejected
  main_contains "$TARGET" || skip_target target-superseded
fi
[[ -x "$DEST_BIN" ]] || skip_target artifact-missing

if [[ "$SERVICE_MANAGER" == launchd && "$JOB_STATUS" == 113 && "$RECHECK_STATUS" != 4 ]]; then
  record error "job-not-loaded" "$INSTALLED" "$TARGET"
  exit 70
fi
FAILURE=""
if ! restart_selected "$DEST_BIN"; then
  FAILURE="restart-failed"
elif ! wait_healthy "$TARGET_REV" "$HEALTH_TIMEOUT"; then
  FAILURE="health-check-failed"
elif [[ "$TARGET" != "$PREVIOUS" ]] && ! wait_guard "$GUARD_TIMEOUT"; then
  FAILURE="delete-guard-not-working"
fi
if [[ -n "$FAILURE" ]]; then
  log "ERROR: $TARGET_REV $FAILURE, rolling back"
  if restore_previous "$PREVIOUS_BIN" "${PREVIOUS:0:12}"; then
    log "==> restored ${PREVIOUS:0:12} and verified health and readiness"
  else
    log "FATAL: rollback could not prove recovery of ${PREVIOUS:0:12}"
    FAILURE="$FAILURE rollback-recovery-unproven"
  fi
  if [[ "$TARGET" != "$PREVIOUS" ]]; then
    mkdir -p "$STATE_DIR/rejected"; touch "$STATE_DIR/rejected/$TARGET"
  fi
  record error "$FAILURE" "$(installed_sha || true)" "$TARGET"
  exit 70
fi

if (( RECHECK_STATUS == 4 )); then
  record recovered "unreachable-daemon-recovered" "$TARGET" "$TARGET"
elif [[ "$TARGET" == "$PREVIOUS" ]]; then
  record recovered "unhealthy-daemon-recovered" "$TARGET" "$TARGET"
else
  record installed "installed" "$TARGET" "$TARGET"
fi
# Retire old artifacts only after a verified success; keep current + previous.
ls -t "$LIBEXEC"/ocean-daemon-* 2>/dev/null | tail -n +$((KEEP + 1)) | while IFS= read -r old; do
  [[ "$old" == "$DEST_BIN" || "$old" == "$PREVIOUS_BIN" ]] || rm -f "$old" || true
done
log "==> updated ${PREVIOUS:0:12} -> $TARGET_REV"
