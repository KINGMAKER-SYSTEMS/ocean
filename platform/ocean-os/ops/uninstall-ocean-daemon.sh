#!/usr/bin/env bash
# Stop + unsupervise the Ocean daemon and its updater (reverse of
# install-ocean-daemon.sh). Boots both jobs out of launchd and removes the
# installed plists. Leaves the repo and the built binary untouched.
set -euo pipefail

LABEL="dev.risingtides.ocean-daemon"
UPDATE_LABEL="dev.risingtides.ocean-daemon-update"
DOMAIN="gui/$(id -u)"
PLIST_DST="$HOME/Library/LaunchAgents/$LABEL.plist"
UPDATE_PLIST_DST="$HOME/Library/LaunchAgents/$UPDATE_LABEL.plist"

echo "==> booting out $DOMAIN/$LABEL"
launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || echo "    (job was not loaded)"

echo "==> removing $PLIST_DST"
rm -f "$PLIST_DST"

# The updater (#631): its 600s interval could promote a new daemon revision
# minutes after an uninstall, so it must go too. The shared install layout
# under ~/.local/libexec/ocean-daemon is left for data recovery, same as the
# binary artifacts.
echo "==> booting out $DOMAIN/$UPDATE_LABEL"
launchctl bootout "$DOMAIN/$UPDATE_LABEL" 2>/dev/null || echo "    (updater was not loaded)"

echo "==> removing $UPDATE_PLIST_DST"
rm -f "$UPDATE_PLIST_DST"

echo "==> done. The daemon is no longer supervised."
echo "    Verify it stopped:  lsof -nP -iTCP:4780 -sTCP:LISTEN   (should print nothing)"
echo "    Commands that chats left in the background go on, for six hours at most."
echo "    Hand-launch again only from a NEUTRAL directory (the daemon refuses to"
echo "    start inside a git repo):"
echo "    cd ~ && OCEAN_YOLO=1 <repo>/target/release/ocean-daemon"
