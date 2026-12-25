#!/bin/sh
# Connects this machine to Ocean on {host}.
#
#   curl -fsSL https://{host}/connect/machine | sh -s <code>
#     --port <number>   if ssh does not listen on port 22 here
#     --gate <path>     to use a gate of your own; Ocean then installs none
#
# Ocean gets an ssh key for this account. It can start one program, the gate
# below, and nothing else: no shell, no files, no way on into your network. You see
# what is added, and nothing is written before you say yes. Only the last line
# starts anything, so half a download does nothing.

gate() {
  cat <<'END_OF_GATE'
{gate}
END_OF_GATE
}

main() {
  url="https://{host}/v1/devices/machine"
  code='' port=22 own_gate='' secret='' id='' written='' connected='' made_folder='' made_keys='' ip=-4
  folder=$HOME/.ocean-gate
  keys=$HOME/.ssh/authorized_keys
  while [ $# -gt 0 ]; do
    option=$1
    shift
    case $option in
      --port) port=${1-} ;;
      --gate) own_gate=${1-} ;;
      *) code=$option && continue ;;
    esac
    [ $# -eq 0 ] || shift
  done
  look_around
  trap finish EXIT
  trap 'exit 129' HUP
  trap 'exit 130' INT
  trap 'exit 143' TERM

  existing=false
  [ -z "$own_gate" ] || existing=true
  about="{\"code\":\"$code\",\"user\":\"$user\",\"port\":$port,\"host_key\":\"$host_key\",\"own_gate\":$existing}"
  # Ocean knows a machine by its address, so all calls use the same kind: IPv4 if it works.
  ask POST knock -d "$about" || { [ "$status" = 000 ] && ip=-6 && ask POST knock -d "$about"; } ||
    stop "${answer:-Ocean does not answer.}"
  secret=$(field secret)
  echo "Number: $(field number)"
  echo 'Type it on the computer that Ocean runs on.'
  wait_for add

  id=$(field id)
  replaces=$(field replaces)
  line="restrict,from=\"$(field from)\",command=\"${own_gate:-$folder/gate $id}\" $(field key)"
  echo
  echo "Ocean on {host} wants to use the account $user here, only through"
  echo "${own_gate:-the gate, for \`status\` and for scripts that you put into $folder/actions}."
  echo
  echo "This line is added to $keys:"
  echo "  $line"
  [ -n "$own_gate" ] || echo "This program is added: $folder/gate"
  forget_keys
  printf '\nAdd this? [y/n] '
  read -r yes </dev/tty
  case $yes in
    y | Y | yes) ;;
    *) stop 'Nothing was changed.' ;;
  esac

  written=yes
  add || stop 'This could not be written.'
  ask POST added || stop "${answer:-Ocean does not answer.}"
  echo 'Ocean tries it…'
  wait_for connected
  connected=yes
  [ -z "$replaces" ] || gate | sh -s "$replaces" leave >/dev/null
  echo 'Connected. Ocean may ask for: status.'
  echo 'To end this, remove the machine in /devices on the computer that Ocean runs on.'
}

# Everything that can be in the way, before Ocean hears of this machine.
look_around() {
  user=$(id -un)
  [ "$(id -u)" -ne 0 ] || stop 'Run this as the account that Ocean may use, not as root.'
  (: </dev/tty) 2>/dev/null || stop 'Run this in a terminal. It asks before it changes anything.'
  case $code in
    '' | *[!A-Za-z0-9-]*) stop 'Copy the whole line from Ocean. It ends in the code.' ;;
  esac
  case $port in
    '' | *[!0-9]*) stop 'Give the port of ssh as a number: --port 2222' ;;
  esac
  case $HOME$own_gate in
    *[!A-Za-z0-9_.:/@=+-]*) stop 'A folder name here has a character that this cannot handle, such as a space.' ;;
  esac
  case $own_gate in
    '') [ ! -L "$folder" ] || stop "$folder is a link. Remove it first." ;;
    /*) [ -x "$own_gate" ] || stop "There is no program $own_gate." ;;
    *) stop 'Give the whole path of your gate, from / on.' ;;
  esac
  if [ -L "$keys" ] || { [ -e "$keys" ] && [ ! -f "$keys" ]; }; then
    stop "$keys is a link or no plain file, so nothing is added to it."
  fi
  command -v ssh-keyscan >/dev/null || stop 'ssh-keyscan is missing here. Install the OpenSSH client.'
  host_key=''
  for kind in ed25519 ecdsa rsa; do
    [ -n "$host_key" ] ||
      host_key=$(ssh-keyscan -T 5 -p "$port" -t "$kind" 127.0.0.1 2>/dev/null | awk '!/^#/ { print $2, $3; exit }')
  done
  [ -n "$host_key" ] || stop "ssh does not answer on port $port of this machine. Turn it on first:
  Mac:   System Settings > General > Sharing > Remote Login
  Linux: sudo systemctl enable --now ssh (or sshd)
If it listens on another port, add: --port <number>"
}

# Ask Ocean. $answer is what it says, $status its HTTP status or 000. The secret
# goes in by a pipe, because other users can read the arguments of a program.
ask() {
  method=$1 path=$2
  shift 2
  said=$(printf 'header = "x-ocean-machine: %s"\n' "$secret" |
    curl -q -s "$ip" -K - -m 30 -X "$method" -H 'content-type: application/json' -w '\n%{http_code}' "$@" "$url/$path")
  status=${said##*"
"}
  answer=${said%"
"*}
  [ "$status" = 200 ]
}

# One value of the answer.
field() {
  printf '%s\n' "$answer" | sed -n "s/^$1 //p"
}

# Wait until Ocean is at this step. An end that Ocean names stops the script.
wait_for() {
  missed=0
  while :; do
    if ask GET self; then
      missed=0
      case $(field state) in
        "$1") return ;;
        waiting | checking) ;;
        *) stop 'Ocean gave an answer that this does not know.' ;;
      esac
    else
      case $status in
        000 | 5??) missed=$((missed + 1)) ;;
        *) stop "$answer" ;;
      esac
      [ $missed -lt 20 ] || stop 'Ocean does not answer any more.'
    fi
    sleep 2
  done
}

# What was typed before the question is no answer to it.
forget_keys() {
  as_it_was=$(stty -g </dev/tty)
  stty -icanon min 0 time 0 </dev/tty && cat </dev/tty >/dev/null
  stty "$as_it_was" </dev/tty
}

add() {
  umask 077
  if [ -z "$own_gate" ]; then
    mkdir -p "$folder/actions" && gate >"$folder/gate.new" &&
      chmod 700 "$folder" "$folder/actions" "$folder/gate.new" &&
      mv -f "$folder/gate.new" "$folder/gate" || return 1
  fi
  if [ ! -d "$HOME/.ssh" ]; then
    mkdir "$HOME/.ssh" && made_folder=yes || return 1
  fi
  if [ ! -e "$keys" ]; then
    : >"$keys" && made_keys=yes || return 1
  fi
  cp -p "$keys" "$keys.$id" && { echo "$line" && cat "$keys"; } >"$keys.$id" && mv -f "$keys.$id" "$keys"
}

undo() {
  rm -f "$keys.$id"
  gate | sh -s "$id" leave >/dev/null || return 1
  [ -z "$made_keys" ] || [ -s "$keys" ] || rm -f "$keys"
  [ -z "$made_folder" ] || rmdir "$HOME/.ssh" 2>/dev/null || :
}

# However this ends: without a connection nothing of it stays.
finish() {
  trap '' HUP INT TERM
  [ -n "$secret" ] && [ -z "$connected" ] || return
  if [ -n "$written" ]; then
    if undo; then
      echo 'What was added is removed again.'
    else
      echo "The line could not be removed. Delete it from $keys: it ends in ocean-$id" >&2
    fi
  fi
  ask DELETE self -m 5
}

stop() {
  printf '%s\n' "$*" >&2
  exit 1
}

main "$@"
