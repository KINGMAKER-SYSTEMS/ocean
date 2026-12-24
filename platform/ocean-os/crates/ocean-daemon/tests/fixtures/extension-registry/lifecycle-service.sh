#!/bin/sh
printf '%s\n' $$ >> "$HOME/starts"
IFS= read -r hello || exit 10
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":[],"resume":null}'
IFS= read -r ready || exit 11
case "$ready" in *'"frame":"ready"'*) printf ready > "$HOME/ready" ;; *) exit 12 ;; esac
while IFS= read -r frame; do
 case "$frame" in
  *'"frame":"ping"'*) nonce=${frame#*\"nonce\":\"}; nonce=${nonce%%\"*}; printf '{"protocol":"ocean.extension.service","version":1,"frame":"pong","nonce":"%s"}\n' "$nonce" ;;
  *'"frame":"shutdown"'*) printf '%s\n' "$frame" >> "$HOME/stops"; printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"shutdown_complete"}'; exit 0 ;;
 esac
done
