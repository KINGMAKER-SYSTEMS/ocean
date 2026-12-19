#!/usr/bin/env bash
# Provision a checksum-verified local STT model and supervise whisper-server.
set -euo pipefail
umask 077

usage() {
  cat <<'USAGE'
Usage: install-whisper-server.sh [--model NAME] [--port PORT] [--sha256 HEX]
       install-whisper-server.sh --uninstall [--purge]

Install Homebrew whisper-cpp and a loopback-only macOS LaunchAgent.
  --model NAME   ggml model name (default: large-v3-turbo-q5_0; e.g. small.en)
  --port PORT    Listen port, 1-65535 (default: 8178)
  --sha256 HEX   Override the expected model SHA-256 (64 hexadecimal digits)
  --uninstall    Unload and remove the LaunchAgent, retaining downloaded models
  --purge        Also remove the model directory; requires --uninstall
  -h, --help     Show this help
USAGE
}

fail() { echo "FATAL: $*" >&2; exit 1; }
usage_error() { echo "ERROR: $*" >&2; usage >&2; exit 64; }
MODEL="large-v3-turbo-q5_0"
PORT="8178"
EXPECTED_SHA=""
UNINSTALL=0
PURGE=0
while [[ "$#" -gt 0 ]]; do
  case "$1" in
    --model|--port|--sha256)
      [[ "$#" -ge 2 && -n "$2" && "$2" != -* ]] || usage_error "$1 requires a value."
      case "$1" in
        --model) MODEL="$2" ;;
        --port) PORT="$2" ;;
        --sha256) EXPECTED_SHA="$2" ;;
      esac
      shift 2 ;;
    --uninstall) UNINSTALL=1; shift ;;
    --purge) PURGE=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) usage_error "Unknown argument: $1" ;;
  esac
done
[[ "$PURGE" == 0 || "$UNINSTALL" == 1 ]] || usage_error "--purge requires --uninstall."
[[ "$MODEL" =~ ^[a-zA-Z0-9][a-zA-Z0-9_.-]*$ ]] || usage_error "Invalid model name."
[[ "$PORT" =~ ^[0-9]{1,5}$ ]] || usage_error "Port must be numeric, 1-65535."
PORT=$((10#$PORT))
[[ "$PORT" -ge 1 && "$PORT" -le 65535 ]] || usage_error "Port must be 1-65535."
[[ -z "$EXPECTED_SHA" || "$EXPECTED_SHA" =~ ^[a-fA-F0-9]{64}$ ]] || usage_error "SHA-256 must be 64 hexadecimal digits."
[[ "$(uname -s)" == Darwin ]] || fail "This installer requires macOS."

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LABEL="dev.risingtides.ocean-whisper"
DOMAIN="gui/$(id -u)"
MODEL_DIR="$HOME/.local/share/ocean/whisper"
PLIST_DST="$HOME/Library/LaunchAgents/$LABEL.plist"
CONVERSION_DIR="$HOME/Library/Caches/ocean-whisper"
PLIST_BACKUP=""
KEEP_BACKUP=0
PROMOTING=0
LOCK_HELD=0
LOCK="$HOME/.local/share/ocean/.whisper-install-lock"
MODEL_TMP=""
PLIST_TMP=""
cleanup() {
  local status=$?
  trap '' INT TERM
  set +e
  if [[ "$PROMOTING" == 1 ]]; then
    if restore_previous; then
      echo "Restored previous LaunchAgent configuration and supervision." >&2
    else
      KEEP_BACKUP=1
      echo "FATAL: previous supervision recovery is unproven; backup: ${PLIST_BACKUP:-none}." >&2
    fi
  fi
  [[ -z "$MODEL_TMP" ]] || rm -f "$MODEL_TMP"
  [[ -z "$PLIST_TMP" ]] || rm -f "$PLIST_TMP"
  if [[ -n "$PLIST_BACKUP" && "$KEEP_BACKUP" == 0 ]]; then rm -f "$PLIST_BACKUP"; fi
  if [[ "$LOCK_HELD" == 1 ]]; then rmdir "$LOCK"; fi
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# Only service-not-found proves absence; observation failures must fail closed.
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
    if launchctl bootstrap "$DOMAIN" "$plist" >/dev/null 2>&1; then return 0; fi
    [[ "$attempt" == 10 ]] || sleep 1
  done
  echo "FATAL: $label bootstrap failed after bounded retries." >&2
  return 1
}

unload_if_loaded() {
  if job_absent "$LABEL"; then return 0; else
    [[ "$?" == 1 ]] || return 1
  fi
  # bootout can race with exit; the subsequent print status is authoritative.
  launchctl bootout "$DOMAIN/$LABEL" >/dev/null 2>&1 || true
  wait_unloaded "$LABEL"
}

# Both operations hold the same owner-only lock through EXIT recovery.
mkdir -p "$(dirname "$LOCK")"
mkdir "$LOCK" 2>/dev/null || fail "Another Whisper operation owns $LOCK; do not remove a live lock."
LOCK_HELD=1

if [[ "$UNINSTALL" == 1 ]]; then
  unload_if_loaded
  rm -f "$PLIST_DST"
  rm -rf "$CONVERSION_DIR"
  if [[ "$PURGE" == 1 ]]; then rm -rf "$MODEL_DIR"; fi
  echo "Removed $LABEL supervision."
  exit 0
fi

export PATH="$PATH:/opt/homebrew/bin:/usr/local/bin"
command -v brew >/dev/null || fail "Homebrew is required; install it before running this script."
if ! brew list --formula whisper-cpp >/dev/null 2>&1; then
  brew install whisper-cpp
fi
WHISPER_BIN="$(command -v whisper-server || true)"
if [[ -z "$WHISPER_BIN" ]]; then
  WHISPER_BIN="$(brew --prefix whisper-cpp)/bin/whisper-server"
fi
# --convert requires ffmpeg on the service PATH, not the interactive PATH.
LAUNCH_PATH="/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
PATH="$LAUNCH_PATH" command -v ffmpeg >/dev/null || \
  fail "FFmpeg is required on the LaunchAgent PATH; run brew install ffmpeg."
[[ "$WHISPER_BIN" == /* && -x "$WHISPER_BIN" ]] || fail "Cannot locate an executable whisper-server."
# Help may be written to stderr and may return nonzero; never start the server.
WHISPER_HELP="$("$WHISPER_BIN" --help 2>&1)" || true
printf '%s\n' "$WHISPER_HELP" | grep -E '(^|[[:space:]])--tmp-dir([[:space:]=,]|$)' >/dev/null || \
  fail "Selected whisper-server lacks --tmp-dir; upgrade Homebrew whisper-cpp."
mkdir -p "$MODEL_DIR" "$HOME/Library/Logs/ocean-whisper" "$(dirname "$PLIST_DST")"
MODEL_PATH="$MODEL_DIR/ggml-$MODEL.bin"
[[ ! -d "$MODEL_PATH" ]] || fail "Model destination is a directory: $MODEL_PATH"
MODEL_URL="https://huggingface.co/ggerganov/whisper.cpp"
if [[ -z "$EXPECTED_SHA" ]]; then
  if [[ "$MODEL" == large-v3-turbo-q5_0 ]]; then
    EXPECTED_SHA="394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2"
  else
    # Never print network errors or response bodies (redirects may carry tokens).
    POINTER="$(curl -fsSL --connect-timeout 30 --max-time 60 \
      "$MODEL_URL/raw/main/ggml-$MODEL.bin" 2>/dev/null)" || fail "Cannot fetch the model's Git LFS pointer."
    EXPECTED_SHA="$(printf '%s\n' "$POINTER" | awk '$1 == "oid" && $2 ~ /^sha256:/ && NF == 2 {sub(/^sha256:/, "", $2); print $2}')"
    [[ "$EXPECTED_SHA" =~ ^[a-fA-F0-9]{64}$ ]] || fail "The model's Git LFS pointer has no valid SHA-256."
  fi
fi
EXPECTED_SHA="$(printf '%s' "$EXPECTED_SHA" | tr '[:upper:]' '[:lower:]')"
model_matches() {
  local actual
  [[ -f "$1" ]] || return 1
  actual="$(shasum -a 256 < "$1")" || return 1
  [[ "${actual%% *}" == "$EXPECTED_SHA" ]]
}
if ! model_matches "$MODEL_PATH"; then
  MODEL_TMP="$(mktemp "$MODEL_DIR/.download.XXXXXX")"
  curl -fsSL --connect-timeout 30 -o "$MODEL_TMP" \
    "$MODEL_URL/resolve/main/ggml-$MODEL.bin" 2>/dev/null || fail "Model download failed."
  model_matches "$MODEL_TMP" || fail "Downloaded model SHA-256 mismatch; existing model was not replaced."
  [[ ! -d "$MODEL_PATH" ]] || fail "Model destination became a directory: $MODEL_PATH"
  mv -f "$MODEL_TMP" "$MODEL_PATH"
  MODEL_TMP=""
fi

# Conversion recordings are private and cleared by the launch wrapper at restart.
[[ ! -L "$CONVERSION_DIR" ]] || fail "Conversion directory must not be a symlink."
mkdir -p "$CONVERSION_DIR"
[[ -O "$CONVERSION_DIR" ]] || fail "Conversion directory must belong to the current user."
chmod 700 "$CONVERSION_DIR"

# Escape XML first, then sed's replacement metacharacters (backslash, &, |).
render_value() {
  [[ "$1" != *$'\n'* && "$1" != *$'\r'* ]] || fail "Paths must not contain newlines."
  printf '%s' "$1" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' \
    -e 's/[\\&|]/\\&/g'
}
RENDER_HOME="$(render_value "$HOME")"
RENDER_BIN="$(render_value "$WHISPER_BIN")"
RENDER_MODEL="$(render_value "$MODEL_PATH")"
PLIST_TMP="$(mktemp "$(dirname "$PLIST_DST")/.ocean-whisper.XXXXXX")"
sed -e "s|__OCEAN_HOME__|$RENDER_HOME|g" \
  -e "s|__WHISPER_SERVER_BIN__|$RENDER_BIN|g" \
  -e "s|__WHISPER_PORT__|$PORT|g" \
  -e "s|__WHISPER_MODEL_PATH__|$RENDER_MODEL|g" \
  "$REPO/deploy/$LABEL.plist" > "$PLIST_TMP"
plutil -lint "$PLIST_TMP"
if grep -Eq '__[[:alnum:]_]+__' "$PLIST_TMP"; then
  fail "Unresolved placeholders in rendered LaunchAgent."
fi
# Snapshot disk configuration and supervision before changing either.
WAS_LOADED=0
if job_absent "$LABEL"; then :; else
  [[ "$?" == 1 ]] || exit 1
  WAS_LOADED=1
fi
[[ ! -d "$PLIST_DST" ]] || fail "LaunchAgent destination is a directory."
if [[ -e "$PLIST_DST" ]]; then
  PLIST_BACKUP="$(mktemp "$(dirname "$PLIST_DST")/.ocean-whisper.backup.XXXXXX")"
  cp "$PLIST_DST" "$PLIST_BACKUP"
elif [[ "$WAS_LOADED" == 1 ]]; then
  fail "Cannot safely reload a loaded job without its previous plist."
fi

restore_previous() {
  # Restore disk state even if launchd observation/recovery is unavailable.
  if [[ -n "$PLIST_BACKUP" ]]; then
    [[ -n "$PLIST_TMP" ]] || PLIST_TMP="$(mktemp "$(dirname "$PLIST_DST")/.ocean-whisper.XXXXXX")" || return 1
    cp "$PLIST_BACKUP" "$PLIST_TMP" || return 1
    mv -f "$PLIST_TMP" "$PLIST_DST" || return 1
    PLIST_TMP=""
  else
    rm -f "$PLIST_DST" || return 1
  fi
  unload_if_loaded || return 1
  if [[ "$WAS_LOADED" == 1 ]]; then bootstrap_unloaded "$LABEL" "$PLIST_DST" || return 1; fi
}

PROMOTING=1
if unload_if_loaded && mv -f "$PLIST_TMP" "$PLIST_DST" && bootstrap_unloaded "$LABEL" "$PLIST_DST"; then
  PROMOTING=0
  PLIST_TMP=""
else
  exit "$?"
fi
echo "Installed $LABEL on 127.0.0.1:$PORT using ggml-$MODEL.bin."
