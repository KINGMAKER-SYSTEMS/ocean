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
# Serialises checkout, checks and artifact preparation, then releases before idle.
RUN_LOCK="$STATE_DIR/.lock"
REPO="${OCEAN_UPDATE_REPO:-$HOME/dev/ocean}"   # private source checkout, never the daemon's cwd
SOURCE_URL="${OCEAN_UPDATE_ORIGIN:-https://github.com/KINGMAKER-SYSTEMS/ocean.git}"
# Optional: `owner/repo` for the GitHub status API. Defaults from the origin URL.
# A token is never required for public repositories; set GITHUB_TOKEN in the
# plist EnvironmentVariables block for a private fork.
BIND="${OCEAN_UPDATE_BIND:-127.0.0.1:4780}"
IDLE_MAX_WAIT="${OCEAN_UPDATE_IDLE_MAX_WAIT:-900}"    # seconds to wait for idle: the floor drains a host 15 min at most
HEALTH_TIMEOUT="${OCEAN_UPDATE_HEALTH_TIMEOUT:-60}"    # seconds to come up healthy
UNLOAD_TIMEOUT="${OCEAN_UPDATE_UNLOAD_TIMEOUT:-60}"    # allow graceful daemon drain
BOOTSTRAP_TIMEOUT="${OCEAN_UPDATE_BOOTSTRAP_TIMEOUT:-10}"
KEEP="${OCEAN_UPDATE_KEEP:-4}"                        # artifacts retained per install
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin:$PATH"
command -v curl >/dev/null || { echo "FATAL: curl is required." >&2; exit 69; }
command -v python3 >/dev/null || { echo "FATAL: python3 is required." >&2; exit 69; }

# --- portable timeout ----------------------------------------------------------
# Stock macOS ships no GNU `timeout`; coreutils provides it, sometimes only as
# `gtimeout`. Without either, run the command under perl's alarm, which outlives
# exec, and report expiry as 124 the way GNU timeout does. Only whole seconds
# are passed here.
if ! command -v timeout >/dev/null; then
  if command -v gtimeout >/dev/null; then
    timeout() { gtimeout "$@"; }
  elif command -v perl >/dev/null; then
    timeout() {
      local status=0
      perl -e 'alarm shift; exec @ARGV or exit 127' "$@" || status=$?
      if (( status == 142 )); then return 124; fi
      return "$status"
    }
  else
    echo "FATAL: timeout (GNU coreutils) or perl is required." >&2
    exit 69
  fi
fi
# --- end portable timeout ------------------------------------------------------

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
import json, pathlib, sys, tempfile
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

# Idle is an observation, not an atomic drain of request intake.
# Both the polling loop and the lock-held recheck share a monotonic deadline.
idle() {
  python3 - "$BIND" "$IDLE_DEADLINE" "$1" "$REPO" "$TARGET" <<'PY_IDLE' | while IFS= read -r diagnostic; do log "$diagnostic"; done
import json, re, subprocess, sys, time
from decimal import Decimal, InvalidOperation

bind, deadline, retry, repo, target = sys.argv[1:]
deadline = float(deadline)
terminal = {"cancelled", "completed", "errored"}
active = {"queued", "running", "waiting_for_permission", "cancelling"}

def get(endpoint):
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise TimeoutError("idle deadline expired")
    timeout = min(3, remaining)
    response = subprocess.run(
        ["curl", "-fsS", "-m", str(timeout), "-w", "\n%{http_code}",
         f"http://{bind}/{endpoint}"],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
        timeout=timeout, check=True,
    ).stdout
    body, _, status = response.rpartition("\n")
    if status != "200":
        raise ValueError(f"{endpoint} returned non-200 HTTP status")
    return body

def observe():
    executing = nonterminal = "unknown"
    sessions = set()
    missing = 0
    try:
        rows = [line.split() for line in get("metrics").splitlines()]
        gauges = [row for row in rows if row and
                  (row[0] == "ocean_turns_in_flight" or
                   row[0].startswith("ocean_turns_in_flight{"))]
        if len(gauges) != 1 or len(gauges[0]) != 2 or gauges[0][0] != "ocean_turns_in_flight":
            raise ValueError("missing or invalid executing-turn gauge")
        value = gauges[0][1]
        if not re.fullmatch(r"[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?", value):
            raise ValueError("invalid executing-turn gauge")
        count = Decimal(value)
        if count < 0 or count != count.to_integral_value():
            raise ValueError("invalid executing-turn count")
        executing = count
    except (OSError, ValueError, InvalidOperation, subprocess.SubprocessError) as exc:
        print(f"Activity observation unavailable: metrics ({type(exc).__name__})", flush=True)
    try:
        body = json.loads(get("v1/requests"))
        if not isinstance(body, dict) or body.get("ok") is not True or not isinstance(body.get("requests"), list):
            raise ValueError("invalid requests response")
        pending = []
        for item in body["requests"]:
            if not isinstance(item, dict) or item.get("state") not in terminal | active:
                raise ValueError("invalid or unknown request state")
            if not isinstance(item.get("request_id"), str) or not item["request_id"]:
                raise ValueError("invalid request ID")
            session = item.get("session_id")
            if session is not None and (not isinstance(session, str) or not session):
                raise ValueError("invalid session ID")
            if item["state"] in active:
                pending.append(session)
        nonterminal = len(pending)
        sessions = {session for session in pending if session is not None}
        missing = pending.count(None)
    except (OSError, ValueError, TypeError, subprocess.SubprocessError) as exc:
        print(f"Activity observation unavailable: requests ({type(exc).__name__})", flush=True)
    print(f"Activity: executing={executing} nonterminal={nonterminal} "
          f"sessions={json.dumps(sorted(sessions))} missing_session_id={missing if nonterminal != 'unknown' else 'unknown'}",
          flush=True)
    return executing == 0 and nonterminal == 0 and time.monotonic() < deadline

while time.monotonic() < deadline:
    if retry == "wait":
        try:
            main = subprocess.check_output(
                ["git", "-C", repo, "rev-parse", "--verify", "refs/remotes/origin/main"],
                stderr=subprocess.DEVNULL, text=True, timeout=max(0, deadline - time.monotonic()),
            ).strip()
        except (OSError, subprocess.SubprocessError):
            sys.exit(3)
        if main != target:
            sys.exit(2)
    if observe():
        sys.exit(0)
    if retry != "wait":
        break
    time.sleep(max(0, min(2, deadline - time.monotonic())))
sys.exit(1)
PY_IDLE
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
  IDLE_DEADLINE="$(python3 -c 'import sys,time; print(time.monotonic() + int(sys.argv[1]))' "$IDLE_MAX_WAIT")" || return 1
  idle wait
}

skip_target() {
  log "SKIP: $TARGET_REV ($1)"
  record skip "$1" "$(installed_sha || true)" "$TARGET"
  exit 0
}

flip() {
  local to="$1"
  local tmp="$LIBEXEC/.current.$$"
  ln -s "$to" "$tmp" && mv -f "$tmp" "$LIBEXEC/current"
}

# Never change persistent launchd overrides. Accept both macOS spellings, and
# refuse incomplete or unrecognisable observations of the disabled map.
label_enabled() {
  timeout "${1:-$BOOTSTRAP_TIMEOUT}" launchctl print-disabled "$DOMAIN" | python3 -c '
import re, sys
block = re.fullmatch(r"\s*disabled services\s*=\s*\{(.*?)\}\s*", sys.stdin.read(), re.S)
if not block:
    sys.exit(1)
seen = {}
for line in block[1].splitlines():
    if not line.strip():
        continue
    entry = re.fullmatch(r"""\s*"([^"]+)"\s*=>\s*(true|false|enabled|disabled)\s*[,;]?\s*""", line)
    if not entry or entry[1] in seen:
        sys.exit(1)
    seen[entry[1]] = entry[2]
sys.exit(1 if seen.get(sys.argv[1]) in ("true", "disabled") else 0)
' "$LABEL"
}

wait_unloaded() {
  local deadline=$((SECONDS + UNLOAD_TIMEOUT)) status remaining
  while (( (remaining = deadline - SECONDS) > 0 )); do
    status=0
    timeout "$remaining" launchctl print "$DOMAIN/$LABEL" >/dev/null 2>&1 || status=$?
    case "$status" in
      113) return 0 ;; # explicit service-not-found, not just any failure
      0) ;;
      *) log "ERROR: cannot establish unload (launchctl print status $status)"; return 1 ;;
    esac
    sleep 1
  done
  log "ERROR: job still loaded after ${UNLOAD_TIMEOUT}s"
  return 1
}

bootstrap_retry() {
  local deadline=$((SECONDS + BOOTSTRAP_TIMEOUT)) status remaining
  while (( (remaining = deadline - SECONDS) > 0 )); do
    if ! label_enabled "$remaining"; then
      log "ERROR: daemon label disabled or override unknown"
      return 1
    fi
    (( (remaining = deadline - SECONDS) > 0 )) || break
    # Even a failed bootstrap can register the job. Never bootstrap over it.
    status=0
    timeout "$remaining" launchctl print "$DOMAIN/$LABEL" >/dev/null 2>&1 || status=$?
    if (( status != 113 )); then
      log "ERROR: refusing bootstrap without proven absence (launchctl print status $status)"
      return 1
    fi
    (( (remaining = deadline - SECONDS) > 0 )) || break
    if timeout "$remaining" launchctl bootstrap "$DOMAIN" "$PLIST_DST"; then
      return 0 # RunAtLoad starts the selected daemon.
    fi
    sleep 1
  done
  log "ERROR: bootstrap retry deadline (${BOOTSTRAP_TIMEOUT}s) exhausted"
  return 1
}

restart_selected() {
  # bootout may report an error while removal is in progress or the job is
  # already absent. Only the subsequent named-job print proves absence.
  timeout "$UNLOAD_TIMEOUT" launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
  wait_unloaded && flip "$1" && bootstrap_retry
}

restore_previous() {
  local failed=0
  if ! label_enabled || ! restart_selected "$PREVIOUS_BIN"; then
    log "ERROR: restart failed for the previous artifact"
    failed=1
    # Restore the selection even if launchd recovery could not be proven.
    if ! flip "$PREVIOUS_BIN"; then
      log "ERROR: could not restore the previous artifact selection"
      return 1
    fi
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
  OCEAN_BUILD_REVISION="$TARGET" cargo build --locked -p ocean-daemon --release --features legacy-chromium --target-dir "$REPO/platform/ocean-os/target"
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
# artifact really is the reviewed sha before trusting the build.
# `ocean-daemon --version` prints `ocean-daemon <rev>` and exits before any
# startup work. The isolated environment (fresh HOME/config/database, an
# unusable loopback port, `OCEAN_UNSUPERVISED=1`, a hard timeout) stays as a
# guard in case a binary ever boots instead. `-dirty` is kept in the capture
# so a dirty build can never match by its first 12 hex digits.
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
rmdir "$RUN_LOCK"
trap - EXIT

# --- 4. Wait for the daemon to go idle (bounded) ------------------------------
WAIT_STATUS=0
wait_for_idle || WAIT_STATUS=$?
case "$WAIT_STATUS" in
  0) ;;
  2) skip_target target-superseded ;;
  3) skip_target target-unverified ;;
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
if ! mkdir "$LOCK" 2>/dev/null; then
  log "SKIP: another install owns $LOCK; will retry next run"
  record skip "install-lock-busy" "$INSTALLED" "$TARGET"
  exit 75
fi
trap 'rmdir "$LOCK" 2>/dev/null || true' EXIT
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
[[ ! -f "$STATE_DIR/rejected/$TARGET" ]] || skip_target sha-rejected
[[ -x "$DEST_BIN" ]] || skip_target artifact-missing

if ! label_enabled; then
  log "SKIP: daemon label disabled or override unknown; refusing to restart"
  record skip "label-disabled-or-unknown" "$INSTALLED" "$TARGET"
  exit 75
fi
if [[ ! -f "$PLIST_DST" ]]; then
  log "FATAL: installed LaunchAgent plist missing; run ops/install-ocean-daemon.sh"
  record error "installed-plist-missing" "$INSTALLED" "$TARGET"
  exit 70
fi
if ! timeout "$UNLOAD_TIMEOUT" launchctl print "$DOMAIN/$LABEL" >/dev/null 2>&1; then
  log "FATAL: cannot confirm $LABEL loaded in launchd; run ops/install-ocean-daemon.sh"
  record error "job-not-loaded" "$INSTALLED" "$TARGET"
  exit 70
fi

# Intake may have changed while acquiring the shared lock. Do not wait here:
# preserve the selection and let a later scheduled run retry.
if ! idle recheck; then
  log "SKIP: daemon not verified idle under install lock; will retry next run"
  record skip "busy-at-promotion" "$INSTALLED" "$TARGET"
  exit 0
fi
MAIN="$(git -C "$REPO" rev-parse --verify refs/remotes/origin/main 2>/dev/null)" ||
  skip_target target-unverified
[[ "$MAIN" == "$TARGET" ]] || skip_target target-superseded

FAILURE=""
if ! restart_selected "$DEST_BIN"; then
  FAILURE="restart-failed"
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
