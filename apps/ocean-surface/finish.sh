#!/usr/bin/env bash
# Ocean Surface finish line — preflight, then launch via run-surface.sh.
#
# Voice credentials are daemon-owned: the proxy never reads or stores an xAI
# key (README "Voice — daemon-owned"), so this script never prompts for one.
# It checks (1) the daemon is reachable, (2) the credentials run-surface.sh
# requires are actually present, (3) the bundle is built, then execs
# run-surface.sh, which serves it.
#
#   ./finish.sh
set -uo pipefail

REPO="$(cd "$(dirname "$0")" && pwd)"
DAEMON="${OCEAN_DAEMON_URL:-http://127.0.0.1:4780}"
AUTH="${OCEAN_SURFACE_AUTH:-on}"
BIND="${OCEAN_SURFACE_BIND:-0.0.0.0:8790}"
BIND_HOST="${BIND%:*}"

bold() { printf '\033[1m%s\033[0m\n' "$1"; }
dim()  { printf '\033[2m%s\033[0m\n' "$1"; }

bold "Ocean Surface — finish line"

# 1. Daemon reachable?
if ! curl -s -m 5 "$DAEMON/health" >/dev/null 2>&1; then
  echo
  bold "⚠ daemon not reachable at $DAEMON"
  echo "Start it first (in the ocean-os repo):"
  echo "    cargo run -p ocean-daemon --release"
  echo "…or set OCEAN_DAEMON_URL to where it's running, then rerun ./finish.sh"
  exit 1
fi
dim "Daemon reachable at $DAEMON"

# 2. Voice is daemon-owned — no key is read, prompted for, or stored here.
#    Point the operator at the daemon's own resolution paths instead.
echo
dim "Voice: credentials live with the daemon, not in this repo."
dim "Set XAI_API_KEY in the daemon's environment (or the auth file 'xai' block) to enable STT/TTS."

# 3. Operator-login preflight — the same gate run-surface.sh enforces, checked
#    before any build so the credential failure is a message, not a FATAL.
if [[ "$AUTH" == "off" ]] && [[ "$BIND_HOST" != "127.0.0.1" && "$BIND_HOST" != "[::1]" ]]; then
  bold "⚠ OCEAN_SURFACE_AUTH=off is allowed only with a loopback bind."
  echo "    Use OCEAN_SURFACE_BIND=127.0.0.1:18790, or enable operator login."
  exit 1
fi
USER_COMPACT="${OCEAN_SURFACE_USER:-}"
USER_COMPACT="${USER_COMPACT//[[:space:]]/}"
PASS_COMPACT="${OCEAN_SURFACE_PASS:-}"
PASS_COMPACT="${PASS_COMPACT//[[:space:]]/}"
if [[ "$AUTH" != "off" ]] && { [[ -z "$USER_COMPACT" ]] || [[ -z "$PASS_COMPACT" ]]; }; then
  echo
  bold "⚠ operator login is on, but OCEAN_SURFACE_USER / OCEAN_SURFACE_PASS are not both set."
  echo "    Export both (run-surface.sh exits FATAL without them), or for trusted localhost:"
  echo "      OCEAN_SURFACE_BIND=127.0.0.1:18790 OCEAN_SURFACE_AUTH=off ./finish.sh"
  exit 1
fi
if [[ "$AUTH" == "off" ]]; then
  dim "Auth off (loopback bind $BIND)."
else
  dim "Operator login on: OCEAN_SURFACE_USER/OCEAN_SURFACE_PASS are set."
fi

# 4. Build the bundle so smoke + launch use current code.
bold "building wasm bundle…"
export PATH="$HOME/.cargo/bin:$PATH"
export RUSTUP_HOME="$HOME/.rustup"; export CARGO_HOME="$HOME/.cargo"
( cd "$REPO" && trunk build --release >/dev/null 2>&1 ) && dim "bundle built" || { bold "✗ trunk build failed"; exit 1; }

# 5. Launch. run-surface.sh builds + serves + proxies; exec into it so Ctrl-C
#    stops cleanly. smoke.sh can be run separately against the live URL.
echo
bold "launching — open the printed URL, then try text + push-to-talk"
exec "$REPO/run-surface.sh"
