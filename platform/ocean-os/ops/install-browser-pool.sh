#!/usr/bin/env bash
# Provision the browser pool: a capped Colima VM on the internal disk, the
# ocean-browser image, and a supervised pool service with bearer-token auth.
set -euo pipefail
umask 077

usage() {
  cat <<'USAGE'
Usage: install-browser-pool.sh [--bind ADDRESS] [--port PORT] [--gateway-port PORT]
       install-browser-pool.sh --uninstall [--purge]

Run the browser pool in a dedicated Colima VM under a macOS LaunchAgent.
  --bind ADDRESS  IPv4 address to listen on (default: `tailscale ip -4`);
                  0.0.0.0 (every interface) is accepted only when given here
  --port PORT     Listen port, 1-65535 (default: 8765)
  --gateway-port PORT
                  Session gateway port on the advertised address, 1-65535 (default: 8768)
  --uninstall     Unload the LaunchAgent and stop the ocean-browsers VM
  --purge         Also delete the VM, the pool files and the token; requires --uninstall
  -h, --help      Show this help
USAGE
}

fail() { echo "FATAL: $*" >&2; exit 1; }
usage_error() { echo "ERROR: $*" >&2; usage >&2; exit 64; }
BIND=""
PORT="8765"
GATEWAY_PORT="8768"
UNINSTALL=0
PURGE=0
while [[ "$#" -gt 0 ]]; do
  case "$1" in
    --bind|--port|--gateway-port)
      [[ "$#" -ge 2 && -n "$2" && "$2" != -* ]] || usage_error "$1 requires a value."
      case "$1" in
        --bind) BIND="$2" ;;
        --port) PORT="$2" ;;
        --gateway-port) GATEWAY_PORT="$2" ;;
      esac
      shift 2 ;;
    --uninstall) UNINSTALL=1; shift ;;
    --purge) PURGE=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) usage_error "Unknown argument: $1" ;;
  esac
done
# A dotted quad with every octet 0-255 and no leading zeros.
OCTET='(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])'
IPV4_RE="^$OCTET\\.$OCTET\\.$OCTET\\.$OCTET$"
[[ "$PURGE" == 0 || "$UNINSTALL" == 1 ]] || usage_error "--purge requires --uninstall."
[[ -z "$BIND" || "$BIND" =~ $IPV4_RE ]] || usage_error "--bind must be an IPv4 address."
[[ "$PORT" =~ ^[0-9]{1,5}$ ]] || usage_error "Port must be numeric, 1-65535."
PORT=$((10#$PORT))
[[ "$PORT" -ge 1 && "$PORT" -le 65535 ]] || usage_error "Port must be 1-65535."
[[ "$GATEWAY_PORT" =~ ^[0-9]{1,5}$ ]] || usage_error "Gateway port must be numeric, 1-65535."
GATEWAY_PORT=$((10#$GATEWAY_PORT))
[[ "$GATEWAY_PORT" -ge 1 && "$GATEWAY_PORT" -le 65535 ]] || usage_error "Gateway port must be 1-65535."
[[ "$GATEWAY_PORT" != "$PORT" ]] || usage_error "--gateway-port must differ from --port."
if [[ "$UNINSTALL" == 0 ]]; then
  HEALTH_ATTEMPTS="${OCEAN_BROWSER_POOL_HEALTH_ATTEMPTS:-30}"
  [[ "$HEALTH_ATTEMPTS" =~ ^[0-9]{1,4}$ && "$((10#$HEALTH_ATTEMPTS))" -ge 1 ]] || \
    usage_error "OCEAN_BROWSER_POOL_HEALTH_ATTEMPTS must be a positive integer."
  HEALTH_ATTEMPTS=$((10#$HEALTH_ATTEMPTS))
fi
[[ "$(uname -s)" == Darwin ]] || fail "This installer requires macOS."

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LABEL="dev.risingtides.ocean-browser-pool"
DOMAIN="gui/$(id -u)"
PROFILE="ocean-browsers"
CONTEXT="colima-$PROFILE"
IMAGE="ocean-browser:latest"
VM_CPUS=12
VM_MEMORY_GIB=48
VM_DISK_GIB=40
# Colima keeps the root filesystem on a second disk (`colima start --help`:
# "--root-disk int  disk size in GiB for the root filesystem (default 20)").
VM_ROOT_DISK_GIB=20
VM_HOST_DISK_GIB=$((VM_DISK_GIB + VM_ROOT_DISK_GIB))
# The pool VM gets a COLIMA_HOME of its own, next to the pool files: every VM
# under one COLIMA_HOME shares one Lima user-v2 network (see vm_is_ours).
# Setting COLIMA_HOME overrides it, but the install refuses a home that holds
# other profiles. Colima keeps every VM disk here; export it so the guard,
# colima and the LaunchAgent agree.
DEFAULT_COLIMA_HOME="$HOME/.local/share/ocean/colima"
export COLIMA_HOME="${COLIMA_HOME:-$DEFAULT_COLIMA_HOME}"
POOL_DIR="$HOME/.local/share/ocean/browser-pool"
# pool_service.py imports the others from its own directory; all are copied
# out of the checkout and promoted or restored together. The FILE_* arrays
# below need one entry per file.
POOL_FILES=(pool_service.py gateway.py desktop_actions.py)
LOG_DIR="$HOME/Library/Logs/ocean-browser-pool"
TOKEN_FILE="$HOME/.config/ocean-rs/browser-pool.env"
PLIST_DST="$HOME/Library/LaunchAgents/$LABEL.plist"
LOCK="$HOME/.local/share/ocean/.browser-pool-install-lock"
PLIST_BACKUP=""
FILE_BACKUP=("" "" "")
FILE_CREATED=(0 0 0)
KEEP_BACKUP=0
PROMOTING=0
LOCK_HELD=0
PLIST_TMP=""
FILE_TMP=("" "" "")
TOKEN_TMP=""
cleanup() {
  local status=$?
  trap '' INT TERM
  set +e
  if [[ "$PROMOTING" == 1 ]]; then
    if restore_previous; then
      echo "Restored previous LaunchAgent configuration and supervision." >&2
    else
      KEEP_BACKUP=1
      echo "FATAL: previous supervision recovery is unproven; backup: ${PLIST_BACKUP:-none}; service backups: ${FILE_BACKUP[*]}." >&2
    fi
  fi
  [[ -z "$PLIST_TMP" ]] || rm -f "$PLIST_TMP"
  for i in "${!POOL_FILES[@]}"; do
    [[ -z "${FILE_TMP[i]}" ]] || rm -f "${FILE_TMP[i]}"
    if [[ -n "${FILE_BACKUP[i]}" && "$KEEP_BACKUP" == 0 ]]; then rm -f "${FILE_BACKUP[i]}"; fi
  done
  [[ -z "$TOKEN_TMP" ]] || rm -f "$TOKEN_TMP"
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

# The plist's ExitTimeOut (180 s) lets the pool drain its boxes on SIGTERM;
# wait past it so a slow drain is not mistaken for a stuck job.
UNLOAD_SECONDS=200
wait_unloaded() {
  local label="$1" attempt
  for ((attempt=0; attempt<=UNLOAD_SECONDS; attempt++)); do
    if job_absent "$label"; then return 0; else
      [[ "$?" == 1 ]] || return 1
    fi
    [[ "$attempt" == "$UNLOAD_SECONDS" ]] || sleep 1
  done
  echo "FATAL: $label did not unload within $UNLOAD_SECONDS seconds." >&2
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
mkdir "$LOCK" 2>/dev/null || fail "Another browser pool operation owns $LOCK; do not remove a live lock."
LOCK_HELD=1

export PATH="$PATH:/opt/homebrew/bin:/usr/local/bin:/usr/sbin"

# Every VM under one COLIMA_HOME shares one Lima user-v2 network. A stale
# address another VM still holds there can route this profile's SSH, and so
# its forwarded docker socket, into that other VM (seen live: Lima refused to
# finish starting, but `colima ssh` would have run as root in the other VM).
# Colima names the guest colima-<profile>, so both paths must report that name
# before the installer runs a root command, a build, or a graceful stop in it.
vm_is_ours() {
  local guest engine
  guest="$(colima ssh --profile "$PROFILE" -- hostname 2>/dev/null)" || return 1
  engine="$(docker --context "$CONTEXT" info --format '{{.Name}}' 2>/dev/null)" || return 1
  [[ "$guest" == "$CONTEXT" && "$engine" == "$CONTEXT" ]]
}

# Directories in COLIMA_HOME (or its _lima) that belong to any other profile.
foreign_profiles() {
  local entry name
  for entry in "$COLIMA_HOME"/* "$COLIMA_HOME"/_lima/*; do
    [[ -d "$entry" ]] || continue
    name="${entry##*/}"
    case "$name" in _*|"$PROFILE"|"$CONTEXT") continue ;; esac
    printf '%s\n' "$name"
  done
}

# The pool service starts the VM itself, and may force it to stop, in processes
# that outlive it. Acting on the VM meanwhile would collide with them. For an
# hour after this script takes its lock the service begins no new one.
wait_for_vm_start() {
  local attempt status
  for ((attempt=0; attempt<=600; attempt++)); do
    status=0
    pgrep -f "^([^ ]*/)?(colima start --profile $PROFILE|limactl stop --force $CONTEXT)( |\$)" >/dev/null || status=$?
    case "$status" in
      0) ;;
      1) return 0 ;;
      *) fail "Cannot tell whether the $PROFILE VM is still starting or stopping." ;;
    esac
    [[ "$attempt" != 0 ]] || echo "Waiting for the $PROFILE VM to finish starting or stopping."
    sleep 1
  done
  fail "The $PROFILE VM has been starting or stopping for 10 minutes; end that colima or limactl process, then run this again."
}

# Kills the VM's own processes and releases its disks. `colima stop --force`
# is not used: it first runs systemctl in the guest.
VM_FORCE_STOP=(env "LIMA_HOME=$COLIMA_HOME/_lima" limactl stop --force "$CONTEXT")

if [[ "$UNINSTALL" == 1 ]]; then
  unload_if_loaded
  rm -f "$PLIST_DST"
  echo "Removed $LABEL supervision."
  wait_for_vm_start
  # Without its COLIMA_HOME colima would act in ~/.colima.
  [[ -d "$COLIMA_HOME" ]] || echo "No VM was looked for: $COLIMA_HOME does not exist. If you installed with another COLIMA_HOME, set it and run this again."
  if [[ -d "$COLIMA_HOME" ]] && command -v colima >/dev/null; then
    if colima status --profile "$PROFILE" >/dev/null 2>&1; then
      # A graceful stop runs commands in the guest; if the guest is not provably
      # this VM, stop it without them.
      if vm_is_ours; then
        colima stop --profile "$PROFILE" || fail "Cannot stop the $PROFILE VM."
      else
        echo "WARNING: cannot prove colima ssh reaches the $PROFILE VM; stopping it without guest commands." >&2
        "${VM_FORCE_STOP[@]}" || fail "Cannot stop the $PROFILE VM."
        # colima stop would remove this; left behind, a reinstall under another
        # COLIMA_HOME would keep using its dead socket.
        docker context rm --force "$CONTEXT" >/dev/null 2>&1 || true
      fi
      echo "Stopped the $PROFILE VM."
    fi
    if [[ "$PURGE" == 1 && ( -e "$COLIMA_HOME/$PROFILE" || -e "$COLIMA_HOME/_lima/$CONTEXT" ) ]]; then
      colima delete --force --data --profile "$PROFILE" || fail "Cannot delete the $PROFILE VM."
      echo "Deleted the $PROFILE VM."
    fi
  fi
  if [[ "$PURGE" == 1 ]]; then
    # colima delete --data can leave the data disk behind (seen live after a
    # first start that never finished); it is this profile's by name.
    [[ "$COLIMA_HOME" != /* ]] || rm -rf "$COLIMA_HOME/_lima/_disks/$CONTEXT"
    rm -rf "$POOL_DIR" "$LOG_DIR"
    rm -f "$TOKEN_FILE"
    # A backup kept after unproven recovery holds the token too.
    rm -f "$(dirname "$PLIST_DST")"/.ocean-browser-pool.backup.*
    echo "Deleted the pool files and token."
    # The default COLIMA_HOME exists only for this VM; an override is left in place.
    if [[ "$COLIMA_HOME" == "$DEFAULT_COLIMA_HOME" && -d "$COLIMA_HOME" && -z "$(foreign_profiles)" ]]; then
      rm -rf "$COLIMA_HOME"
      echo "Deleted $COLIMA_HOME."
    fi
  fi
  exit 0
fi

# Every path the VM disk, image layers, or pool state live in must resolve to
# the internal disk; a symlink into /Volumes counts as external.
# Colima 0.10 keeps the root disk under _lima/colima-<profile> and the --disk
# data disk under _lima/_disks/colima-<profile>/datadisk.
VM_DIRS=("$COLIMA_HOME/_lima/$CONTEXT" "$COLIMA_HOME/_lima/_disks/$CONTEXT")
for path in "$COLIMA_HOME" "$COLIMA_HOME/$PROFILE" "$COLIMA_HOME/_lima" \
            "$COLIMA_HOME/_lima/_disks" "${VM_DIRS[@]}" "$POOL_DIR"; do
  [[ "$path" == /* ]] || fail "COLIMA_HOME must be an absolute path."
  resolved="$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$path")" || \
    fail "Cannot resolve $path."
  # APFS is case-insensitive by default, so /volumes is /Volumes.
  case "$(printf '%s' "$resolved/" | tr '[:upper:]' '[:lower:]')" in
    /volumes/*) fail "$path resolves to $resolved, under /Volumes; the browser pool must stay on the internal disk." ;;
  esac
done
FOREIGN="$(foreign_profiles | tr '\n' ' ')"
[[ -z "$FOREIGN" ]] || fail "COLIMA_HOME $COLIMA_HOME also holds other Colima profiles (${FOREIGN% }); VMs there share one network with the pool VM. Unset COLIMA_HOME to use $DEFAULT_COLIMA_HOME, or point it at a directory of its own."

# Listen on the tailnet address unless --bind says otherwise. Every-interface
# binding is never chosen implicitly.
TAILSCALE_BIN="$(command -v tailscale || true)"
[[ -n "$TAILSCALE_BIN" ]] || TAILSCALE_BIN="/Applications/Tailscale.app/Contents/MacOS/Tailscale"
tailnet_ipv4() {
  local address
  [[ -x "$TAILSCALE_BIN" ]] || return 1
  address="$("$TAILSCALE_BIN" ip -4 2>/dev/null | head -n 1)" || return 1
  [[ "$address" =~ $IPV4_RE && "$address" != 0.0.0.0 ]] || return 1
  printf '%s\n' "$address"
}
if [[ -z "$BIND" ]]; then
  BIND="$(tailnet_ipv4)" || fail "Cannot read this host's Tailscale IPv4 address; pass --bind ADDRESS."
fi
ADVERTISE="$BIND"
if [[ "$BIND" == 0.0.0.0 ]]; then
  echo "WARNING: --bind 0.0.0.0 listens on every interface; the bearer token is the only guard." >&2
  ADVERTISE="$(tailnet_ipv4)" || fail "--bind 0.0.0.0 needs a Tailscale IPv4 address to advertise."
fi

command -v python3 >/dev/null || fail "python3 is required."
PYTHON_BIN="$(command -v python3)"
[[ "$PYTHON_BIN" == /* && -x "$PYTHON_BIN" ]] || fail "Cannot locate an executable python3."
if ! command -v colima >/dev/null || ! command -v docker >/dev/null; then
  command -v brew >/dev/null || fail "Homebrew is required to install colima and docker."
  command -v colima >/dev/null || brew install colima
  command -v docker >/dev/null || brew install docker
fi
# The pool service runs `docker` from the LaunchAgent PATH, not the interactive PATH.
LAUNCH_PATH="/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
PATH="$LAUNCH_PATH" command -v docker >/dev/null || \
  fail "The docker CLI is required on the LaunchAgent PATH; run brew install docker."
# It starts the VM after a reboot from the same PATH.
for tool in colima limactl; do
  PATH="$LAUNCH_PATH" command -v "$tool" >/dev/null || \
    fail "$tool is required on the LaunchAgent PATH; run brew install colima."
done
for file in "${POOL_FILES[@]}" ocean-pool-egress; do
  [[ -f "$REPO/ops/browser-pool/$file" ]] || fail "Missing $REPO/ops/browser-pool/$file."
done

# An older Colima without these flags would silently mount the operator's home
# or size the root disk on its own; refuse instead.
COLIMA_HELP="$(colima start --help 2>&1)" || fail "Cannot read colima start --help."
[[ "$COLIMA_HELP" == *"disable with 'none'"* ]] || \
  fail "This Colima cannot start a VM without host mounts (--mount none); upgrade colima."
[[ "$COLIMA_HELP" == *"--root-disk"* ]] || \
  fail "This Colima has no --root-disk flag, so the VM's host disk use is not bounded; upgrade colima."

# Both VM disks are sparse files under COLIMA_HOME that can grow to their full
# size, so the host must have room for whatever they have not yet allocated.
existing_parent() {
  local path="$1"
  while [[ ! -e "$path" ]]; do path="$(dirname "$path")"; done
  printf '%s\n' "$path"
}
ALLOCATED_KIB=0
for dir in "${VM_DIRS[@]}"; do
  [[ -e "$dir" ]] || continue
  kib="$(du -sk "$dir" | awk 'NR == 1 { print $1 }')" || fail "Cannot measure $dir."
  [[ "$kib" =~ ^[0-9]+$ ]] || fail "Cannot measure $dir."
  ALLOCATED_KIB=$((ALLOCATED_KIB + kib))
done
FREE_KIB="$(df -Pk "$(existing_parent "$COLIMA_HOME")" | awk 'NR == 2 { print $4 }')" || \
  fail "Cannot read free space for $COLIMA_HOME."
[[ "$FREE_KIB" =~ ^[0-9]+$ ]] || fail "Cannot read free space for $COLIMA_HOME."
NEEDED_KIB=$((VM_HOST_DISK_GIB * 1024 * 1024 - ALLOCATED_KIB))
if [[ "$NEEDED_KIB" -gt "$FREE_KIB" ]]; then
  fail "The $PROFILE VM can use up to $VM_HOST_DISK_GIB GiB ($VM_DISK_GIB GiB data + $VM_ROOT_DISK_GIB GiB root) and needs $((NEEDED_KIB / 1024 / 1024)) GiB more; only $((FREE_KIB / 1024 / 1024)) GiB is free."
fi
mkdir -p "$POOL_DIR/seeds" "$LOG_DIR" "$(dirname "$PLIST_DST")" "$(dirname "$TOKEN_FILE")"
# Colima silently ignores a COLIMA_HOME that does not exist and uses ~/.colima,
# next to the operator's other VMs (seen live), so it must exist before any
# colima command below.
mkdir -p "$COLIMA_HOME"
for file in "${POOL_FILES[@]}"; do
  [[ ! -d "$POOL_DIR/$file" ]] || fail "Service destination is a directory: $POOL_DIR/$file"
done

# The token lives in an owner-only env file next to federation.env and mesh.env.
# It is never printed and never passed as a process argument.
TOKEN_RE='^[A-Za-z0-9._~+/-]{16,}=*$'
if [[ -e "$TOKEN_FILE" || -L "$TOKEN_FILE" ]]; then
  [[ -f "$TOKEN_FILE" && ! -L "$TOKEN_FILE" && -O "$TOKEN_FILE" ]] || \
    fail "$TOKEN_FILE must be a regular file owned by the current user."
  chmod 600 "$TOKEN_FILE"
  TOKEN="$(sed -n 's/^OCEAN_BROWSER_POOL_TOKEN=//p' "$TOKEN_FILE" | head -n 1)"
  [[ "$TOKEN" =~ $TOKEN_RE ]] || \
    fail "$TOKEN_FILE holds no valid OCEAN_BROWSER_POOL_TOKEN; fix it, or remove it to generate a new token."
else
  TOKEN="$(openssl rand -hex 32)" || fail "Cannot generate a token."
  [[ "$TOKEN" =~ ^[0-9a-f]{64}$ ]] || fail "Token generation returned an unexpected value."
  TOKEN_TMP="$(mktemp "$(dirname "$TOKEN_FILE")/.browser-pool.env.XXXXXX")"
  printf 'OCEAN_BROWSER_POOL_TOKEN=%s\n' "$TOKEN" > "$TOKEN_TMP"
  mv -f "$TOKEN_TMP" "$TOKEN_FILE"
  TOKEN_TMP=""
fi

# Converge the VM to the capped shape. A running VM with the right shape is left
# alone; a wrong shape is restarted with the caps. --activate=false keeps the
# operator's current docker context; --mount none keeps the operator's files
# out of the VM. docker build streams its context over the API, so no mount is
# needed for the image.
vm_matches() {
  local listing
  listing="$(colima list --json)" || return 2
  printf '%s\n' "$listing" | python3 -c '
import json, sys
name, cpus, memory = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]) << 30
for line in sys.stdin:
    if line.strip():
        vm = json.loads(line)
        if vm.get("name") == name:
            sys.exit(0 if (vm.get("cpus"), vm.get("memory"), vm.get("runtime")) == (cpus, memory, "docker") else 1)
sys.exit(2)
' "$PROFILE" "$VM_CPUS" "$VM_MEMORY_GIB"
}
# Lima's rendered lima.yaml is what the VM actually mounts; colima.yaml's
# `mounts: []` means "mount home", so it cannot be trusted for this.
vm_mounts_host() {
  python3 -c '
import sys
try:
    lines = open(sys.argv[1]).read().splitlines()
except OSError:
    sys.exit(2)
for i, line in enumerate(lines):
    if line.split("#")[0].rstrip() in ("mounts:", "mounts: []", "mounts: null"):
        if line.rstrip().endswith(":"):
            rest = [l for l in lines[i + 1:] if l.strip()]
            sys.exit(0 if rest and rest[0].lstrip().startswith("-") else 1)
        sys.exit(1)
sys.exit(1)
' "$COLIMA_HOME/_lima/$CONTEXT/lima.yaml"
}
wait_for_vm_start
if colima status --profile "$PROFILE" >/dev/null 2>&1; then
  vm_status=0
  vm_matches || vm_status=$?
  if [[ "$vm_status" == 0 ]]; then
    vm_mounts_host && vm_status=1
  fi
  case "$vm_status" in
    0) ;;
    1) echo "The $PROFILE VM does not match its caps; restarting it."
       colima stop --profile "$PROFILE" || fail "Cannot stop the $PROFILE VM." ;;
    *) fail "Cannot read the $PROFILE VM shape from colima list." ;;
  esac
fi
# The pool service runs this same command when it finds the VM down (after a
# reboot). Every flag matters: without --mount none Colima mounts the home.
VM_START=(colima start --profile "$PROFILE" --runtime docker --cpu "$VM_CPUS" --memory "$VM_MEMORY_GIB"
  --disk "$VM_DISK_GIB" --root-disk "$VM_ROOT_DISK_GIB" --mount none --activate=false)
if ! colima status --profile "$PROFILE" >/dev/null 2>&1; then
  "${VM_START[@]}" || fail "Cannot start the $PROFILE VM."
fi
mount_status=0
vm_mounts_host || mount_status=$?
case "$mount_status" in
  1) ;;
  0) fail "The $PROFILE VM still mounts host directories despite --mount none; run --uninstall and check colima." ;;
  *) fail "Cannot read $COLIMA_HOME/_lima/$CONTEXT/lima.yaml to prove the VM has no host mounts." ;;
esac
vm_is_ours || fail "colima ssh or the $CONTEXT docker context does not reach the $PROFILE VM; another VM on the shared Colima network may hold its address. Run --uninstall --purge, then install again with COLIMA_HOME set to a directory of its own."

docker --context "$CONTEXT" build --tag "$IMAGE" "$REPO/ops/browser-pool" || \
  fail "Cannot build $IMAGE in the $CONTEXT docker context."

# Boxes must not reach Lima's host gateway (192.168.5.2 is the Mac's loopback,
# where every box's CDP port is forwarded), the tailnet or private ranges.
# ocean-pool-egress installs that firewall in DOCKER-USER inside the VM. A
# Colima provision entry (mode `ready`, run on every VM start after dockerd is
# up) installs and applies it, because iptables state does not survive a VM
# restart; dockerd itself never touches DOCKER-USER rules. It is applied right
# now as well, then checked, which includes a box resolving a public name and
# reaching it on TCP 443 (so it runs after the image build, before any box).
EGRESS_SRC="$REPO/ops/browser-pool/ocean-pool-egress"
EGRESS_BIN="/usr/local/sbin/ocean-pool-egress"
if grep -qx 'OCEAN_POOL_EGRESS' "$EGRESS_SRC"; then
  fail "$EGRESS_SRC must not contain the heredoc terminator line OCEAN_POOL_EGRESS."
fi
PROVISION_BODY="sudo mkdir -p /usr/local/sbin
sudo tee $EGRESS_BIN >/dev/null <<'OCEAN_POOL_EGRESS'
$(cat "$EGRESS_SRC")
OCEAN_POOL_EGRESS
sudo chmod 0755 $EGRESS_BIN
sudo $EGRESS_BIN apply"
# Colima re-encodes colima.yaml on every start and drops comments it does not
# know, so ownership is marked inside the script itself, where it survives as
# data, together with a digest of the body that follows it.
PROVISION_MARK="# ocean-browser-pool managed provision sha256=$(printf '%s' "$PROVISION_BODY" | \
  python3 -c 'import hashlib, sys; print(hashlib.sha256(sys.stdin.buffer.read()).hexdigest())')"
PROVISION="$PROVISION_MARK
$PROVISION_BODY"
COLIMA_CONFIG="$COLIMA_HOME/$PROFILE/colima.yaml"
[[ -f "$COLIMA_CONFIG" ]] || fail "Colima did not write $COLIMA_CONFIG."
# Rewrite the top-level provision key only when it is empty or holds exactly one
# entry carrying our mark; refuse entries someone else wrote.
OCEAN_PROVISION="$PROVISION" python3 - "$COLIMA_CONFIG" <<'PY' || fail "Cannot add the egress firewall to $COLIMA_CONFIG."
import os, sys
path = sys.argv[1]
script = os.environ["OCEAN_PROVISION"]
mark_prefix = "# ocean-browser-pool managed provision "
mark = script.splitlines()[0]
block = ["provision:", "  - mode: ready", "    script: |"]
block += [("      " + line) if line else "" for line in script.splitlines()]
lines = open(path).read().splitlines()
tops = [i for i, line in enumerate(lines) if line.startswith("provision:")]
if len(tops) > 1:
    print(f"{path} has more than one provision key.", file=sys.stderr)
    sys.exit(3)
if not tops:
    new = lines + block
else:
    start = tops[0]
    stop = start + 1
    while stop < len(lines) and (not lines[stop].strip() or lines[stop][0].isspace()):
        stop += 1
    while stop > start + 1 and not lines[stop - 1].strip():
        stop -= 1  # keep blank lines that separate the next key
    value = lines[start].split("#")[0].strip()
    body = lines[start + 1:stop]
    entries = [l for l in body if l.lstrip().startswith("- ")]
    level = min((len(l) - len(l.lstrip()) for l in entries), default=0)
    entries = [l for l in entries if len(l) - len(l.lstrip()) == level]
    text = "\n".join(body)
    empty = value in ("provision: null", "provision: []") or (value == "provision:" and not body)
    ours = value == "provision:" and len(entries) == 1 and mark_prefix in text
    if not (empty or ours):
        print(f"{path} already has provision entries this installer did not write.", file=sys.stderr)
        sys.exit(3)
    if ours and mark in text:
        sys.exit(0)  # our current script is already there, in whatever style Colima saved it
    new = lines[:start] + block + lines[stop:]
tmp = path + ".ocean-tmp"
with open(tmp, "w") as handle:
    handle.write("\n".join(new) + "\n")
os.chmod(tmp, os.stat(path).st_mode & 0o777)
os.replace(tmp, path)
PY
printf '%s\n' "$PROVISION" | colima ssh --profile "$PROFILE" -- sh -s || \
  fail "Cannot apply the box egress firewall in the $PROFILE VM."
colima ssh --profile "$PROFILE" -- sudo "$EGRESS_BIN" check || \
  fail "The box egress check failed in the $PROFILE VM: the firewall is not in place, or boxes cannot reach the internet."

# Escape XML first, then sed's replacement metacharacters (backslash, &, |).
render_value() {
  [[ "$1" != *$'\n'* && "$1" != *$'\r'* ]] || fail "Paths must not contain newlines."
  printf '%s' "$1" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' \
    -e 's/[\\&|]/\\&/g'
}
RENDER_HOME="$(render_value "$HOME")"
RENDER_PYTHON="$(render_value "$PYTHON_BIN")"
RENDER_TOKEN="$(render_value "$TOKEN")"
RENDER_COLIMA_HOME="$(render_value "$COLIMA_HOME")"
# pool_service.py shlex-splits this one; it holds a path.
RENDER_FORCE_STOP="$(render_value "$(python3 -c 'import shlex, sys; print(shlex.join(sys.argv[1:]))' "${VM_FORCE_STOP[@]}")")"
PLIST_TMP="$(mktemp "$(dirname "$PLIST_DST")/.ocean-browser-pool.XXXXXX")"
sed -e "s|__OCEAN_HOME__|$RENDER_HOME|g" \
  -e "s|__PYTHON3_BIN__|$RENDER_PYTHON|g" \
  -e "s|__POOL_BIND__|$BIND|g" \
  -e "s|__POOL_PORT__|$PORT|g" \
  -e "s|__POOL_GATEWAY_PORT__|$GATEWAY_PORT|g" \
  -e "s|__POOL_ADVERTISE_HOST__|$ADVERTISE|g" \
  -e "s|__POOL_TOKEN__|$RENDER_TOKEN|g" \
  -e "s|__COLIMA_HOME__|$RENDER_COLIMA_HOME|g" \
  -e "s|__VM_START_COMMAND__|${VM_START[*]}|g" \
  -e "s|__VM_FORCE_STOP_COMMAND__|$RENDER_FORCE_STOP|g" \
  "$REPO/deploy/$LABEL.plist" > "$PLIST_TMP"
plutil -lint "$PLIST_TMP" >/dev/null || fail "Rendered LaunchAgent is not a valid plist."
if grep -Eq '__[[:alnum:]_]+__' "$PLIST_TMP"; then
  fail "Unresolved placeholders in rendered LaunchAgent."
fi
for i in "${!POOL_FILES[@]}"; do
  FILE_TMP[i]="$(mktemp "$POOL_DIR/.pool_service.XXXXXX")"
  cp "$REPO/ops/browser-pool/${POOL_FILES[i]}" "${FILE_TMP[i]}"
done

# Snapshot the service copy and supervision before changing either of them.
WAS_LOADED=0
if job_absent "$LABEL"; then :; else
  [[ "$?" == 1 ]] || exit 1
  WAS_LOADED=1
fi
[[ ! -d "$PLIST_DST" ]] || fail "LaunchAgent destination is a directory."
if [[ -e "$PLIST_DST" ]]; then
  PLIST_BACKUP="$(mktemp "$(dirname "$PLIST_DST")/.ocean-browser-pool.backup.XXXXXX")"
  cp "$PLIST_DST" "$PLIST_BACKUP"
elif [[ "$WAS_LOADED" == 1 ]]; then
  fail "Cannot safely reload a loaded job without its previous plist."
fi
for i in "${!POOL_FILES[@]}"; do
  if [[ -e "$POOL_DIR/${POOL_FILES[i]}" ]]; then
    FILE_BACKUP[i]="$(mktemp "$POOL_DIR/.pool_service.backup.XXXXXX")"
    cp -p "$POOL_DIR/${POOL_FILES[i]}" "${FILE_BACKUP[i]}"
  else
    FILE_CREATED[i]=1
  fi
done

restore_previous() {
  # Restore disk state even if launchd observation/recovery is unavailable.
  local i
  for i in "${!POOL_FILES[@]}"; do
    if [[ -n "${FILE_BACKUP[i]}" ]]; then
      mv -f "${FILE_BACKUP[i]}" "$POOL_DIR/${POOL_FILES[i]}" || return 1
      FILE_BACKUP[i]=""
    elif [[ "${FILE_CREATED[i]}" == 1 ]]; then
      rm -f "$POOL_DIR/${POOL_FILES[i]}" || return 1
    fi
  done
  if [[ -n "$PLIST_BACKUP" ]]; then
    [[ -n "$PLIST_TMP" ]] || PLIST_TMP="$(mktemp "$(dirname "$PLIST_DST")/.ocean-browser-pool.XXXXXX")" || return 1
    cp "$PLIST_BACKUP" "$PLIST_TMP" || return 1
    mv -f "$PLIST_TMP" "$PLIST_DST" || return 1
    PLIST_TMP=""
  else
    rm -f "$PLIST_DST" || return 1
  fi
  unload_if_loaded || return 1
  if [[ "$WAS_LOADED" == 1 ]]; then bootstrap_unloaded "$LABEL" "$PLIST_DST" || return 1; fi
}

# Return the running PID supervised by launchd for $LABEL.
managed_job_pid() {
  local info pid
  info="$(launchctl print "$DOMAIN/$LABEL" 2>/dev/null)" || return 1
  pid="$(printf '%s\n' "$info" | awk '
    /^\tstate = running$/ { running = 1 }
    /^\tpid = [0-9]+$/ { pid = $3 }
    END { if (running && pid + 0 > 0) print pid }
  ')"
  [[ -n "$pid" ]] || return 1
  printf '%s\n' "$pid"
}

# Require PID $1 to be the sole IPv4 listener reachable on $2:$3.
listener_owned_by_pid() {
  local expected="$1" host="$2" port="$3" output pids
  [[ "$expected" =~ ^[0-9]+$ ]] || return 1
  output="$(lsof -nP -i4TCP:"$port" -sTCP:LISTEN -F pn 2>/dev/null)" || return 1
  pids="$(printf '%s\n' "$output" | awk -v port="$port" -v bind="$host" '
    /^p/ { pid = ($0 ~ /^p[0-9]+$/) ? substr($0, 2) : ""; next }
    pid != "" && ($0 == ("n" bind ":" port) || $0 == ("n*:" port)) { print pid }
  ' | sort -u)" || return 1
  [[ "$pids" == "$expected" ]]
}

# The API and the session gateway (bound to the advertised address) both belong to the job.
listeners_owned_by_pid() {
  listener_owned_by_pid "$1" "$BIND" "$PORT" && listener_owned_by_pid "$1" "$ADVERTISE" "$GATEWAY_PORT"
}

# With our job unloaded, any IPv4 listener left on the port belongs to someone else.
port_taken() {
  lsof -nP -i4TCP:"$1" -sTCP:LISTEN -F p 2>/dev/null | grep -q '^p'
}

# Proves the managed job owns the listener and answers an authorized /health.
# The bearer header goes to curl as a config file on stdin, never as an argument.
wait_for_health() {
  local url="http://$ADVERTISE:$PORT/health" attempt status="" job_pid="" verified_pid=""
  for ((attempt=1; attempt<=HEALTH_ATTEMPTS; attempt++)); do
    job_pid="$(managed_job_pid)" || job_pid=""
    if [[ -n "$job_pid" ]] && listeners_owned_by_pid "$job_pid"; then
      status="$(printf 'header = "Authorization: Bearer %s"\n' "$TOKEN" | \
        curl -q -sS --noproxy '*' -o /dev/null -w '%{http_code}' \
        --connect-timeout 2 --max-time 10 -K - "$url" 2>/dev/null)" || status=""
      if [[ "$status" == 200 ]]; then
        verified_pid="$(managed_job_pid)" || verified_pid=""
        if [[ "$verified_pid" == "$job_pid" ]] && listeners_owned_by_pid "$job_pid"; then
          return 0
        fi
      fi
    fi
    [[ "$attempt" == "$HEALTH_ATTEMPTS" ]] || sleep 1
  done
  echo "FATAL: $LABEL did not answer HTTP 200 on $url after $HEALTH_ATTEMPTS attempts; see $LOG_DIR/stderr.log." >&2
  return 1
}

PROMOTING=1
if unload_if_loaded; then
  for port in "$PORT" "$GATEWAY_PORT"; do
    if port_taken "$port"; then
      echo "FATAL: another process listens on port $port; free it or choose another port." >&2
      exit 1
    fi
  done
  for i in "${!POOL_FILES[@]}"; do
    mv -f "${FILE_TMP[i]}" "$POOL_DIR/${POOL_FILES[i]}" || exit 1
    FILE_TMP[i]=""
  done
  mv -f "$PLIST_TMP" "$PLIST_DST" || exit 1
  PLIST_TMP=""
else
  exit "$?"
fi
if bootstrap_unloaded "$LABEL" "$PLIST_DST" && wait_for_health; then
  PROMOTING=0
else
  exit "$?"
fi
echo "Browser pool answered http://$ADVERTISE:$PORT/health."
echo "Set the daemon's [browser] pool_url to http://$ADVERTISE:$PORT"
echo "The session gateway listens on $ADVERTISE:$GATEWAY_PORT."
echo "The pool token is OCEAN_BROWSER_POOL_TOKEN in $TOKEN_FILE (owner-only; not printed)."
echo "Installed $LABEL on $BIND:$PORT with the $PROFILE VM and $IMAGE."
echo "The $PROFILE VM can use up to $VM_HOST_DISK_GIB GiB of host disk ($VM_DISK_GIB GiB data + $VM_ROOT_DISK_GIB GiB root) under $COLIMA_HOME."
