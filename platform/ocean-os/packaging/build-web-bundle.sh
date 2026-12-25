#!/usr/bin/env bash
# Build the web app that goes inside the daemon: afterwards build it with
# OCEAN_WEB_BUNDLE=<folder>.
#
#   packaging/build-web-bundle.sh [--allow-dirty] <empty folder>
#
# In the checkout only the ignored `target` folder of apps/ocean-surface changes.
# Exit 3: a tool is missing. --allow-dirty is for local work: the daemon names the
# commit that the app comes from.
set -euo pipefail

TRUNK=0.21.14 # as in .github/workflows/ci.yml
WASM=wasm32-unknown-unknown

ALLOW_DIRTY=""
if [[ "${1:-}" == --allow-dirty ]]; then
  ALLOW_DIRTY=1
  shift
fi
[[ $# == 1 && -n "$1" ]] || { echo "usage: $0 [--allow-dirty] <empty folder>" >&2; exit 64; }
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd -P)"
mkdir -p "$1"
OUT="$(cd "$1" && pwd -P)"
[[ -z "$(ls -A "$OUT")" ]] || { echo "error: $OUT is not empty" >&2; exit 64; }
cd "$ROOT/apps/ocean-surface"

# The same clean environment as build_env in apps/ocean-surface/packaging/build_desktop.py.
for name in $(compgen -e); do
  case "$name" in
    OCEAN_* | TAURI_* | TRUNK_* | APPLE_* | RUSTUP_TOOLCHAIN | CARGO_TARGET_DIR | NO_COLOR | RUSTFLAGS | CARGO_ENCODED_RUSTFLAGS)
      unset "$name" ;;
  esac
done

if [[ "$(trunk --version 2>/dev/null)" != "trunk $TRUNK" ]]; then
  echo "error: the web app needs trunk $TRUNK: cargo install --locked trunk@$TRUNK" >&2
  exit 3
fi
RUST="$(rustc --print sysroot || true)"
if [[ ! -d "$RUST/lib/rustlib/$WASM/lib" ]]; then
  echo "error: the web app needs the Rust target $WASM: run 'rustup target add $WASM' in $PWD" >&2
  exit 3
fi
if [[ -z "$ALLOW_DIRTY" ]]; then
  CHANGED="$(git status --porcelain -- .)"
  if [[ -n "$CHANGED" ]]; then
    printf 'error: apps/ocean-surface has uncommitted changes:\n%s\n' "$CHANGED" >&2
    exit 65
  fi
fi

# Everybody who gets to the door can read these files. Without this Rust writes the
# folders of this computer into them.
CRATES="${CARGO_HOME:-$HOME/.cargo}"
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$CRATES=/cargo"$'\x1f'"--remap-path-prefix=$RUST=/rust"$'\x1f'"--remap-path-prefix=$ROOT=/ocean"
trunk build --release --locked --dist "$OUT"

[[ -f "$OUT/index.html" ]] || { echo "error: there is no index.html in the web app" >&2; exit 1; }
MODULES=0
while IFS= read -r module; do
  # A broken wasm-opt has left a file of zeros before, and said that it was done.
  if [[ "$(head -c 8 "$module" | od -An -tx1 | tr -d ' \n')" != 0061736d01000000 ]]; then
    echo "error: $module is not WebAssembly" >&2
    exit 1
  fi
  MODULES=$((MODULES + 1))
done < <(find "$OUT" -name '*.wasm')
(( MODULES > 0 )) || { echo "error: there is no WebAssembly in the web app" >&2; exit 1; }
for folder in "$HOME" "$CRATES" "$RUST" "$ROOT"; do
  if LC_ALL=C grep -rqF -- "$folder/" "$OUT"; then
    echo "error: the web app names a folder of this computer" >&2
    exit 1
  fi
done

# Compressed, as it is inside the daemon.
find "$OUT" -type f -exec gzip -c {} + | wc -c |
  awk '{ printf "==> web app: %.1f MB inside the daemon\n", $1 / 1000000 }'
