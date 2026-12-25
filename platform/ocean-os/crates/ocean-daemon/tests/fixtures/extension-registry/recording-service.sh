#!/bin/sh
# Keeps every frame it gets as "<its process> <frame>", and its place as the
# example in docs/examples/extensions/turn-counter does. It has a helper process of
# its own. While "crash" is in its data folder it ends before the handshake, and
# while "freeze" is there it acknowledges no event and keeps its place.
set -eu
sleep 300 </dev/null >/dev/null 2>&1 &
echo "$$ $!" >>"$HOME/started"
if [ -e "$HOME/crash" ]; then exit 17; fi

field() {
  value=${frame#*\""$1"\":\"}
  value=${value%%\"*}
}

send() {
  printf '{"protocol":"ocean.extension.service","version":1,"frame":%s}\n' "$1"
}

keep() {
  IFS= read -r frame && printf '%s %s\n' "$$" "$frame" >>"$HOME/frames"
}

keep
field daemon_boot_id
boot=$value
field activation_epoch
activation=$value
resume=null
if [ -f "$HOME/place" ]; then
  read -r last_boot last_activation last <"$HOME/place"
  resume="{\"daemon_boot_id\":\"$last_boot\",\"activation_epoch\":\"$last_activation\",\"after_sequence\":\"$last\"}"
fi
send "\"service_hello\",\"subscriptions\":[\"daemon_started\",\"session_started\",\"turn_started\",\"permission_requested\",\"permission_resolved\",\"tool_started\",\"tool_finished\",\"turn_finished\",\"daemon_stopping\"],\"resume\":$resume"

while keep; do
  case $frame in
  *'"frame":"event"'*)
    if [ -e "$HOME/freeze" ]; then continue; fi
    field sequence
    echo "$boot $activation $value" >"$HOME/place"
    send "\"ack\",\"sequence\":\"$value\""
    ;;
  *'"frame":"ping"'*)
    field nonce
    send "\"pong\",\"nonce\":\"$value\""
    ;;
  *'"frame":"shutdown"'*)
    send '"shutdown_complete"'
    exit 0
    ;;
  esac
done
