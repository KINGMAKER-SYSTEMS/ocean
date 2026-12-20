#!/bin/sh
set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
config_root=${OCEAN_CONFIG_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/ocean-rs}
plugin_dir=${OCEAN_PLUGINS_DIR:-$config_root/plugins}/ocean-desktop-control
helper_src=$here/native/.build/release/deskd

# Installs a self-contained copy: the manifest, the entry script, the pilot
# package (without tests or caches) and, once built, the native helper at
# bin/deskd. Never restarts the daemon and never starts the pilot.
case "${1:-install}" in
  install)
    if [ -f "$plugin_dir/plugin.toml" ] && ! grep -q '^name = "ocean-desktop-control"$' "$plugin_dir/plugin.toml"; then
      printf 'refusing to overwrite a different plugin in %s\n' "$plugin_dir" >&2
      exit 1
    fi
    mkdir -p "$plugin_dir"
    install -m 0644 "$here/plugin.toml" "$plugin_dir/plugin.toml"
    install -m 0755 "$here/ocean-desktop-control.py" "$plugin_dir/ocean-desktop-control.py"

    # Replace the pilot package as a whole so no stale module survives.
    rm -rf "$plugin_dir/pilot"
    if [ -d "$here/pilot" ]; then
      (cd "$here" && find pilot -type d \( -name tests -o -name __pycache__ \) -prune -o -type f -name '*.py' -print) |
        while IFS= read -r file; do
          mkdir -p "$plugin_dir/$(dirname -- "$file")"
          install -m 0644 "$here/$file" "$plugin_dir/$file"
        done
      printf 'installed pilot package: %s/pilot\n' "$plugin_dir"
    else
      printf 'warning: no pilot package in %s; the pilot cannot start from this install\n' "$here" >&2
    fi

    if [ -x "$helper_src" ]; then
      mkdir -p "$plugin_dir/bin"
      install -m 0755 "$helper_src" "$plugin_dir/bin/deskd"
      printf 'installed native helper: %s/bin/deskd\n' "$plugin_dir"
      start="cd '$plugin_dir' && DESKD_BIN='$plugin_dir/bin/deskd' python3 -m pilot serve"
    else
      rm -f "$plugin_dir/bin/deskd"
      rmdir "$plugin_dir/bin" 2>/dev/null || true
      printf 'native helper not built yet: %s is missing\n' "$helper_src"
      printf 'build it with: cd %s/native && swift build -c release\n' "$here"
      printf 'then run this installer again\n'
      start="cd '$plugin_dir' && python3 -m pilot serve"
    fi

    printf 'installed ocean-desktop-control plugin: %s\n' "$plugin_dir"
    printf 'start the pilot with: %s\n' "$start"
    printf 'restart ocean-daemon to load the plugin\n'
    ;;
  uninstall)
    rm -f "$plugin_dir/plugin.toml" "$plugin_dir/ocean-desktop-control.py" "$plugin_dir/bin/deskd"
    rm -rf "$plugin_dir/pilot"
    rmdir "$plugin_dir/bin" 2>/dev/null || true
    rmdir "$plugin_dir" 2>/dev/null || true
    printf 'uninstalled ocean-desktop-control plugin\n'
    ;;
  *)
    printf 'usage: %s [install|uninstall]\n' "$0" >&2
    exit 2
    ;;
esac
