#!/usr/bin/env bash
# Keep the supervised Ocean daemon current with reviewed main (#499).
#
# Runs every 10 minutes from launchd (dev.risingtides.ocean-daemon-update).
# Each run is idempotent and fails closed: nothing is restarted unless main is
# ahead of the installed revision AND its required checks are green AND a
# release binary actually builds AND the daemon is idle. A failed build or
# promotion rejects that sha. A failed promotion also attempts verified rollback.
#
# Install layout (shared with ops/install-ocean-daemon.sh):
#   ~/.local/libexec/ocean-daemon/ocean-daemon-<full-sha>   immutable artifacts
#   ~/.local/libexec/ocean-daemon/current                    -> artifact
#   ~/.local/libexec/ocean-daemon/launch.sh                  exec's current
#   ~/.local/libexec/ocean-daemon/update/state.json          last update result
#   ~/.local/libexec/ocean-daemon/update/log                 rolling updater log
set -euo pipefail
umask 077

LABEL="dev.risingtides.ocean-daemon"
DOMAIN="gui/$(id -u)"
LIBEXEC="$HOME/.local/libexec/ocean-daemon"
PLIST_DST="$HOME/Library/LaunchAgents/$LABEL.plist"
STATE_DIR="$LIBEXEC/update"
STATUS="$STATE_DIR/state.json"
LOG="$STATE_DIR/log"
# The SAME lock ops/install-ocean-daemon.sh holds. Both entry points promote,
# restart, roll back and retire the same `current` selection, so they must be
# one transaction: a hand-run installer during an update run is refused (and
# vice versa) instead of interleaving promotion with a stale rollback.
LOCK="$LIBEXEC/.install-lock"
# Serialises this updater's own runs only; never held across a build or restart.
RUN_LOCK="$STATE_DIR/.lock"
REPO="${OCEAN_UPDATE_REPO:-$HOME/dev/ocean}"   # private source checkout, never the daemon's cwd
SOURCE_URL="${OCEAN_UPDATE_ORIGIN:-https://github.com/KINGMAKER-SYSTEMS/ocean.git}"
# Optional: `owner/repo` for the GitHub status API. Defaults from the origin URL.
# A token is never required for public repositories; set GITHUB_TOKEN in the
# plist EnvironmentVariables block for a private fork.
BIND="${OCEAN_UPDATE_BIND:-127.0.0.1:4780}"
IDLE_MAX_WAIT="${OCEAN_UPDATE_IDLE_MAX_WAIT:-1800}"   # seconds to wait for idle
HEALTH_TIMEOUT="${OCEAN_UPDATE_HEALTH_TIMEOUT:-60}"    # seconds to come up healthy
KEEP="${OCEAN_UPDATE_KEEP:-4}"                        # artifacts retained per install
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin:$PATH"
command -v curl >/dev/null || { echo "FATAL: curl is required." >&2; exit 69; }
command -v python3 >/dev/null || { echo "FATAL: python3 is required." >&2; exit 69; }

mkdir -p "$STATE_DIR"
if ! mkdir "$RUN_LOCK" 2>/dev/null; then
  # launchd will not overlap a run with itself, but a hand-run must not race it.
  echo "SKIP: another update run owns $RUN_LOCK" >&2
  exit 75
fi
trap 'rmdir "$RUN_LOCK" 2>/dev/null || true' EXIT
log() { printf '%s %s\n' "$(date '+%Y-%m-%dT%H:%M:%S%z')" "$*" | tee -a "$LOG" >&2; }

# Every terminal outcome is recorded so operators can read what happened
# without the log: `installed_sha`, `target_sha`, `result` and `reason`.
record() {
  local result="$1" reason="$2" installed="${3:-}" target="${4:-}"
  python3 - "$STATUS" "$result" "$reason" "$installed" "$target" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" <<'PY'
import json, pathlib, sys
status, result, reason, installed, target, now = sys.argv[1:]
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
}
tmp = path.with_name(path.name + ".tmp")
tmp.write_text(json.dumps(state, indent=2) + "\n")
tmp.replace(path)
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

endpoint_matches() {
  local endpoint="$1" rev="$2" deadline="$3" remaining
  remaining=$((deadline - SECONDS))
  (( remaining > 0 )) || return 1
  (( remaining <= 3 )) || remaining=3
  # Readiness can return HTTP 200 with ok=false. Keep response bodies out of logs.
  curl -fsS -m "$remaining" "http://$BIND/$endpoint" 2>/dev/null |
    python3 -c '
import json, sys
try:
    body = json.load(sys.stdin)
except ValueError:
    sys.exit(1)
valid = isinstance(body, dict) and body.get("ok") is True and body.get("rev") == sys.argv[1]
sys.exit(0 if valid else 1)
' "$rev"
}

# Idle = no executing turns and every admitted request is terminal. Same
# observation ops/install-ocean-daemon.sh makes before promotion. A turn
# admitted after the last poll is not protected by this script.
idle() {
  local deadline="$1" remaining
  remaining=$((deadline - SECONDS))
  (( remaining > 0 )) || return 1
  (( remaining <= 3 )) || remaining=3
  if ! curl -fsS -m "$remaining" "http://$BIND/metrics" 2>/dev/null > "$STATE_DIR/metrics"; then
    log "activity unavailable: metrics"; return 1
  fi
  remaining=$((deadline - SECONDS))
  (( remaining > 0 )) || return 1
  (( remaining <= 3 )) || remaining=3
  if ! curl -fsS -m "$remaining" "http://$BIND/v1/requests" 2>/dev/null > "$STATE_DIR/requests.json"; then
    log "activity unavailable: requests"; return 1
  fi
  local observation status=0
  observation="$(python3 - "$STATE_DIR/metrics" "$STATE_DIR/requests.json" <<'PYOBS'
import json, math, sys
try:
    metrics = [line.split() for line in open(sys.argv[1]).read().splitlines()]
    samples = [p for p in metrics if p and p[0] == "ocean_turns_in_flight"]
    if len(samples) != 1 or len(samples[0]) != 2:
        raise ValueError()
    gauges = [float(samples[0][1])]
    if len(gauges) != 1 or not math.isfinite(gauges[0]) or gauges[0] < 0 or not gauges[0].is_integer():
        raise ValueError()
    requests = json.load(open(sys.argv[2]))
    if requests.get("ok") is not True or not isinstance(requests.get("requests"), list):
        raise ValueError()
    terminal = {"cancelled", "completed", "errored"}
    states = terminal | {"queued", "running", "waiting_for_permission", "cancelling"}
    active = []
    for item in requests["requests"]:
        if item.get("state") not in states:
            raise ValueError()
        if item["state"] not in terminal:
            session = item.get("session_id") or "unknown"
            if not isinstance(session, str) or not session:
                raise ValueError()
            active.append(session)
    print(f"activity: executing={int(gauges[0])} nonterminal={len(active)} sessions={','.join(sorted(set(active))) or '-'}")
    sys.exit(0 if gauges[0] == 0 and not active else 1)
except (OSError, ValueError, KeyError, AttributeError, TypeError):
    print("activity unavailable: invalid observation")
    sys.exit(1)
PYOBS
)" || status=$?
  log "$observation"
  (( SECONDS < deadline )) && return "$status"
  return 1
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
  local deadline=$((SECONDS + IDLE_MAX_WAIT))
  while (( SECONDS < deadline )); do
    if idle "$deadline"; then return 0; fi
    (( SECONDS < deadline )) || break
    sleep 1
  done
  return 1
}

# launchd bootout is asynchronous. Allow more than the default 20s drain,
# and accept only launchctl's explicit "service not found" (113) as unloaded.
wait_unloaded() {
  local label="${1:-$LABEL}" deadline=$((SECONDS + ${OCEAN_DAEMON_UNLOAD_TIMEOUT:-60})) status
  while (( SECONDS < deadline )); do
    if launchctl print "$DOMAIN/$label" >/dev/null 2>&1; then
      :
    else
      status=$?
      [[ "$status" == 113 ]] && return 0
    fi
    sleep 1
  done
  return 1
}

bootstrap_retry() {
  local label="$1" plist="$2" deadline=$((SECONDS + ${OCEAN_DAEMON_BOOTSTRAP_TIMEOUT:-10})) status
  while (( SECONDS < deadline )); do
    # Never bootstrap over an existing or unobservably unloaded job, including
    # one which a failed bootstrap may nevertheless have registered.
    if launchctl print "$DOMAIN/$label" >/dev/null 2>&1; then
      return 1
    else
      status=$?
      [[ "$status" == 113 ]] || return 1
    fi
    launchctl bootstrap "$DOMAIN" "$plist" && return 0
    sleep 1
  done
  return 1
}

flip() {
  local to="$1"
  local tmp="$LIBEXEC/.current.$$"
  ln -s "$to" "$tmp" && mv -f "$tmp" "$LIBEXEC/current"
}

restore_previous() {
  local failed=0
  if ! flip "$PREVIOUS_BIN"; then
    log "ERROR: could not restore the previous artifact selection"
    return 1
  fi
  launchctl bootout "$DOMAIN/$LABEL" >/dev/null 2>&1 || true
  if ! wait_unloaded; then
    log "ERROR: previous job did not unload; refusing rollback bootstrap"
    return 1
  fi
  if ! bootstrap_retry "$LABEL" "$PLIST_DST"; then
    log "ERROR: bootstrap failed for the previous artifact"
    failed=1
  fi
  if ! wait_healthy "${PREVIOUS:0:12}" "$HEALTH_TIMEOUT"; then
    log "ERROR: previous revision ${PREVIOUS:0:12} was not healthy and ready within ${HEALTH_TIMEOUT}s"
    failed=1
  fi
  return "$failed"
}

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
  git clone --quiet "$SOURCE_URL" "$REPO" || { record error "clone-failed" "$INSTALLED" ""; exit 70; }
fi
if ! git -C "$REPO" rev-parse --is-inside-work-tree >/dev/null 2>&1 &&
   ! git -C "$REPO" rev-parse --is-bare-repository >/dev/null 2>&1; then
  log "FATAL: $REPO is not a usable git checkout"
  record error "checkout-not-a-repository" "$INSTALLED" ""
  exit 64
fi
if ! git -C "$REPO" fetch --quiet origin main; then
  log "SKIP: fetch failed (offline?)"
  record skip "fetch-failed" "$INSTALLED" ""
  exit 75
fi
TARGET="$(git -C "$REPO" rev-parse origin/main)"
TARGET_REV="${TARGET:0:12}"
if [[ "$TARGET" == "$INSTALLED" ]]; then
  record current "main-equals-installed" "$INSTALLED" "$TARGET"
  exit 0
fi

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
# CI intentionally skips builds for unaffected components.
for run in runs:
    allowed = ("success", "skipped")
    if run.get("name") not in required:
        allowed += ("neutral",)
    if run.get("conclusion") not in allowed:
        print("failed"); sys.exit(0)
print("green")
PY
)"
else
  rm -f "$CHECKS_JSON"
fi
case "$CHECK_STATE" in
  green) ;;
  pending) log "SKIP: $TARGET_REV checks pending"; record skip "checks-pending" "$INSTALLED" "$TARGET"; exit 0 ;;
  failed) log "SKIP: $TARGET_REV required checks failed; not retrying this sha"; record skip "checks-failed" "$INSTALLED" "$TARGET"; exit 0 ;;
  *) log "SKIP: cannot read check status for $TARGET_REV"; record skip "checks-unknown" "$INSTALLED" "$TARGET"; exit 75 ;;
esac

# A sha whose build or first boot previously failed is never retried while it
# stays main: a broken main should not crash-loop the updater into a rebuild
# every 10 minutes. Fixing main produces a new sha, which IS picked up.
if [[ -f "$STATE_DIR/rejected/$TARGET" ]]; then
  log "SKIP: $TARGET_REV was rejected earlier; waiting for a new main"
  record skip "sha-rejected" "$INSTALLED" "$TARGET"
  exit 0
fi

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
build_prepared() (
  set +e
  cd "$REPO/platform/ocean-os" || exit 21
  cargo build --locked -p ocean-daemon --release --features legacy-chromium --target-dir "$REPO/platform/ocean-os/target"
)
BUILD_STATUS=0
build_prepared > "$BUILD_LOG" 2>&1 || BUILD_STATUS=$?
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
# artifact really is the reviewed sha before trusting the build. The daemon has
# no `--version` flag: run from a neutral cwd it either exits through the
# launchd supervision guard without printing a rev, or boots. So the rev is
# read from a brief, isolated smoke boot instead: fresh HOME/config/database,
# a non-4780 loopback port, `OCEAN_UNSUPERVISED=1` (deliberate, local-only),
# bounded by a hard timeout. `-dirty` is kept in the capture so a dirty build
# can never match by its first 12 hex digits.
built_rev() {
  local probe_home="$STATE_DIR/probe-home"
  rm -rf "$probe_home"; mkdir -p "$probe_home"
  ( cd "$probe_home" && env -i PATH="$PATH" HOME="$probe_home" OCEAN_UNSUPERVISED=1 \
      OCEAN_BIND=127.0.0.1:1 OCEAN_ALLOW_REPO_CWD=1 \
      timeout 20 "$BIN" --version 2>/dev/null ) | grep -oE '[0-9a-f]{12}(-dirty)?' | head -1 || true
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
DEST_BIN="$LIBEXEC/ocean-daemon-$TARGET"
if [[ ! -e "$DEST_BIN" ]]; then
  install -m 0755 "$BIN" "$DEST_BIN.tmp" && mv -f "$DEST_BIN.tmp" "$DEST_BIN"
fi
if ! cmp -s "$BIN" "$DEST_BIN"; then
  log "SKIP: an artifact for $TARGET_REV already exists with different content; leaving it alone"
  record skip "artifact-collision" "$INSTALLED" "$TARGET"
  exit 65
fi
record built "built $TARGET_REV; waiting for idle" "$INSTALLED" "$TARGET"

# --- 4. Wait for the daemon to go idle (bounded) ------------------------------
if ! wait_for_idle; then
  log "SKIP: daemon busy or activity unavailable after ${IDLE_MAX_WAIT}s; will retry next run"
  record skip "busy-after-wait" "$INSTALLED" "$TARGET"
  exit 0
fi

# --- 5. Flip current, restart, health-check, roll back on failure --------------
PREVIOUS="$INSTALLED"
PREVIOUS_BIN="$LIBEXEC/ocean-daemon-$PREVIOUS"
if [[ ! -x "$PREVIOUS_BIN" ]]; then
  log "FATAL: current selection points at a missing artifact; refusing to flip"
  record error "previous-artifact-missing" "$INSTALLED" "$TARGET"
  exit 70
fi
if ! launchctl print "$DOMAIN/$LABEL" >/dev/null 2>&1; then
  log "FATAL: $LABEL is not loaded in launchd; run ops/install-ocean-daemon.sh"
  record error "job-not-loaded" "$INSTALLED" "$TARGET"
  exit 70
fi

# From here on `current` and the supervised service change, so hold the same
# installation lock the installer holds. It is taken only now: a build or an
# idle wait can last half an hour and must not block a hand-run install.
# Under this lock the selection is re-read: a completed installer may already
# have promoted a different revision, which must never be rolled back.
if ! mkdir "$LOCK" 2>/dev/null; then
  log "SKIP: another install owns $LOCK; will retry next run"
  record skip "install-lock-busy" "$INSTALLED" "$TARGET"
  exit 75
fi
trap 'rmdir "$LOCK" 2>/dev/null || true; rmdir "$RUN_LOCK" 2>/dev/null || true' EXIT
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

if ! launchctl print-disabled "$DOMAIN" > "$STATE_DIR/disabled"; then
  record skip "disabled-policy-unavailable" "$INSTALLED" "$TARGET"
  exit 75
fi
if ! python3 - "$STATE_DIR/disabled" "$LABEL" <<'PY'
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
then
  record skip "disabled-policy-refused" "$INSTALLED" "$TARGET"
  exit 75
fi

# This is still an observation, not an atomic intake fence: keep intake quiet
# until the named job has drained and restarted.
if ! idle "$((SECONDS + 6))"; then
  record skip "activity-changed-or-unavailable" "$INSTALLED" "$TARGET"
  exit 0
fi
[[ -f "$PLIST_DST" ]] || { record error "installed-plist-missing" "$INSTALLED" "$TARGET"; exit 70; }
flip "$DEST_BIN"
FAILURE=""
launchctl bootout "$DOMAIN/$LABEL" >/dev/null 2>&1 || true
if ! wait_unloaded; then
  FAILURE="unload-failed"
elif ! bootstrap_retry "$LABEL" "$PLIST_DST"; then
  FAILURE="bootstrap-failed"
elif ! wait_healthy "$TARGET_REV" "$HEALTH_TIMEOUT"; then
  FAILURE="health-check-failed"
fi
if [[ -n "$FAILURE" ]]; then
  log "ERROR: $TARGET_REV $FAILURE, rolling back"
  if restore_previous; then
    log "==> restored ${PREVIOUS:0:12} and verified health and readiness"
  else
    log "FATAL: rollback could not prove recovery of ${PREVIOUS:0:12}"
    FAILURE="$FAILURE rollback-recovery-unproven"
  fi
  mkdir -p "$STATE_DIR/rejected"; touch "$STATE_DIR/rejected/$TARGET"
  record error "$FAILURE" "$(installed_sha || true)" "$TARGET"
  exit 70
fi

record installed "installed" "$TARGET" "$TARGET"
# Retire old artifacts only after a verified success; keep current + previous.
ls -t "$LIBEXEC"/ocean-daemon-* 2>/dev/null | tail -n +$((KEEP + 1)) | while IFS= read -r old; do
  [[ "$old" == "$DEST_BIN" || "$old" == "$PREVIOUS_BIN" ]] || rm -f "$old" || true
done
log "==> updated ${PREVIOUS:0:12} -> $TARGET_REV"
