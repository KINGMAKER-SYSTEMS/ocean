# Shared by the source and package daemon updaters. Source from Bash.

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
    return 69
  fi
fi
# --- end portable timeout ------------------------------------------------------

start_idle_deadline() {
  IDLE_DEADLINE="$(python3 -c 'import sys,time; print(time.monotonic() + int(sys.argv[1]))' "$IDLE_MAX_WAIT")"
}

# Idle is an observation, not an atomic drain of request intake.
# Both the polling loop and the lock-held recheck share a monotonic deadline.
idle() {
  python3 - "$BIND" "$IDLE_DEADLINE" "$1" "${2:-}" "${3:-}" "${ALLOW_UNREACHABLE_RECOVERY:-0}" <<'PY_IDLE' | while IFS= read -r diagnostic; do log "$diagnostic"; done
import json, re, subprocess, sys, time
from decimal import Decimal, InvalidOperation

bind, deadline, retry, repo, target, allow_recovery = sys.argv[1:]
deadline = float(deadline)
terminal = {"cancelled", "completed", "errored"}
active = {"queued", "running", "waiting_for_permission", "cancelling"}

def get(endpoint):
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise TimeoutError("idle deadline expired")
    timeout = min(3, remaining)
    response = subprocess.run(
        ["curl", "--noproxy", "*", "-fsS", "-m", str(timeout), "-w", "\n%{http_code}",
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
    unreachable = set()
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
        if (isinstance(exc, subprocess.TimeoutExpired) or
                isinstance(exc, subprocess.CalledProcessError) and exc.returncode in {7, 28, 52, 56}):
            unreachable.add("metrics")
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
        if (isinstance(exc, subprocess.TimeoutExpired) or
                isinstance(exc, subprocess.CalledProcessError) and exc.returncode in {7, 28, 52, 56}):
            unreachable.add("requests")
        print(f"Activity observation unavailable: requests ({type(exc).__name__})", flush=True)
    print(f"Activity: executing={executing} nonterminal={nonterminal} "
          f"sessions={json.dumps(sorted(sessions))} missing_session_id={missing if nonterminal != 'unknown' else 'unknown'}",
          flush=True)
    if allow_recovery == "1" and unreachable == {"metrics", "requests"}:
        try:
            get("health")
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as exc:
            if isinstance(exc, subprocess.TimeoutExpired) or exc.returncode in {7, 28, 52, 56}:
                print("Daemon unreachable; supervised recovery required", flush=True)
                sys.exit(4)
        except (OSError, ValueError, subprocess.SubprocessError):
            pass
    return executing == 0 and nonterminal == 0 and time.monotonic() < deadline

while time.monotonic() < deadline:
    if retry == "wait" and repo:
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

publish_artifact() {
  local source="$1" dest="$2" temporary
  if [[ ! -e "$dest" ]]; then
    temporary="$(mktemp "$LIBEXEC/.release.XXXXXX")" || return 1
    if install -m 0755 "$source" "$temporary"; then
      # A concurrent updater can publish the same revision. Never overwrite it.
      python3 -c 'import os, sys; os.link(*sys.argv[1:])' "$temporary" "$dest" 2>/dev/null || true
    fi
    rm -f "$temporary"
  fi
  [[ -f "$dest" && ! -L "$dest" && -x "$dest" ]] && cmp -s "$source" "$dest"
}

flip() {
  local to="$1"
  local tmp="$LIBEXEC/.current.$$"
  ln -s "$to" "$tmp" || return 1
  python3 -c 'import os, sys; os.replace(*sys.argv[1:])' "$tmp" "$LIBEXEC/current" || {
    rm -f "$tmp"
    return 1
  }
}

# Never change persistent launchd overrides. Accept both macOS spellings, and
# refuse incomplete or unrecognisable observations of the disabled map.
label_enabled() {
  timeout "${1:-$BOOTSTRAP_TIMEOUT}" launchctl print-disabled "$DOMAIN" 2>/dev/null | python3 -c '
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
    if timeout "$remaining" launchctl bootstrap "$DOMAIN" "$PLIST_DST" >/dev/null 2>&1; then
      return 0 # RunAtLoad starts the selected daemon.
    fi
    sleep 1
  done
  log "ERROR: bootstrap retry deadline (${BOOTSTRAP_TIMEOUT}s) exhausted"
  return 1
}

# Only the source updater auto-detects. Package callers already prove listener
# ownership and may leave SYSTEMD_UNIT unset (the historical default).
detect_supervisor() {
  case "$(uname -s)" in
    Darwin) SERVICE_MANAGER=launchd ;;
    Linux)
      SERVICE_MANAGER=systemd
      local unit state
      SYSTEMD_UNIT=""
      for unit in ocean-rs.service ocean-daemon.service; do
        state="$(timeout "$BOOTSTRAP_TIMEOUT" systemctl --user show -p LoadState --value "$unit" 2>/dev/null)" || return 1
        case "$state" in
          loaded)
            [[ -z "$SYSTEMD_UNIT" ]] || return 1 # ambiguous ownership
            SYSTEMD_UNIT="$unit" ;;
          not-found) ;;
          *) return 1 ;;
        esac
      done
      [[ -n "$SYSTEMD_UNIT" ]] ;;
    *) return 1 ;;
  esac
}

service_enabled() {
  if [[ "${SERVICE_MANAGER:-launchd}" == systemd ]]; then
    local state unit="${SYSTEMD_UNIT:-ocean-daemon.service}"
    state="$(timeout "$BOOTSTRAP_TIMEOUT" systemctl --user show -p LoadState --value "$unit" 2>/dev/null)" || return 1
    [[ "$state" == loaded ]] || return 1
    state="$(timeout "$BOOTSTRAP_TIMEOUT" systemctl --user show -p UnitFileState --value "$unit" 2>/dev/null)" || return 1
    case "$state" in enabled|enabled-runtime|static) ;; *) return 1 ;; esac
  else
    label_enabled
  fi
}

restart_selected() {
  if [[ "${SERVICE_MANAGER:-launchd}" == systemd ]]; then
    local state unit="${SYSTEMD_UNIT:-ocean-daemon.service}"
    # Stop must finish before changing selection, even when the service is dead.
    timeout "$UNLOAD_TIMEOUT" systemctl --user stop "$unit" >/dev/null 2>&1 || return 1
    state="$(timeout "$BOOTSTRAP_TIMEOUT" systemctl --user show -p ActiveState --value "$unit" 2>/dev/null)" || return 1
    [[ "$state" == inactive || "$state" == failed ]] || return 1
    # A crashed service may have exhausted StartLimitBurst. Clear only this
    # unit's failure/rate-limit counters, never its enable/disable policy.
    timeout "$BOOTSTRAP_TIMEOUT" systemctl --user reset-failed "$unit" >/dev/null 2>&1 || return 1
    flip "$1" &&
      timeout "$BOOTSTRAP_TIMEOUT" systemctl --user restart "$unit" >/dev/null 2>&1
    return
  fi
  timeout "$UNLOAD_TIMEOUT" launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
  wait_unloaded && flip "$1" && bootstrap_retry
}

# Wait until the delete guard of a newly started version works, for at most $1
# seconds. Bash refuses every command while it does not. Use this only after a
# new version starts: a guard that breaks later must not restart the daemon.
wait_guard() {
  local deadline=$((SECONDS + $1)) remaining state
  while (( (remaining = deadline - SECONDS) > 0 )); do
    (( remaining <= 3 )) || remaining=3
    # Versions without a delete guard do not report one.
    state="$(curl --noproxy '*' -fsS -m "$remaining" "http://$BIND/health" 2>/dev/null |
      python3 -c '
import json, sys
guard = json.load(sys.stdin).get("delete_guard")
print(guard["state"] if guard else "absent")
' 2>/dev/null)" || state=unknown
    case "$state" in
      absent|active|off|unsupported) return 0 ;;
      broken) return 1 ;;
    esac
    sleep 1
  done
  return 1
}

restore_previous() {
  local previous_bin="$1" previous_rev="$2" failed=0
  if ! service_enabled || ! restart_selected "$previous_bin"; then
    log "ERROR: restart failed for the previous artifact"
    failed=1
    # Restore the selection even if launchd recovery could not be proven.
    if ! flip "$previous_bin"; then
      log "ERROR: could not restore the previous artifact selection"
      return 1
    fi
  fi
  if ! wait_healthy "$previous_rev" "$HEALTH_TIMEOUT"; then
    log "ERROR: previous revision $previous_rev did not pass health verification within ${HEALTH_TIMEOUT}s"
    failed=1
  fi
  return "$failed"
}
