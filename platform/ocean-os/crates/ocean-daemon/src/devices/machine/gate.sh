#!/bin/sh
# Ocean's gate. ssh starts it for Ocean's key, whatever Ocean asks for:
#
#   'ocean-gate' '<name>' '--requester' '<who>' '<argument>'...
#
# `status` and `leave` are built in. Any other name runs the file with that name
# in ~/.ocean-gate/actions, if it is a program of this user that nobody else can
# change. It gets the arguments, and $OCEAN_REQUESTER says who asks. That happens
# at most 50 times a day (UTC). ~/.ocean-gate/log has a line for every call.
#
# To end the connection by hand: ~/.ocean-gate/gate <id> leave

main() {
  id=${1-}
  if [ "${2-}" = leave ]; then
    leave
  fi

  rest="${SSH_ORIGINAL_COMMAND-} "
  set --
  while [ -n "$rest" ]; do
    word=${rest#\'}
    word=${word%%\'*}
    case $word in
      '' | *..* | *[!A-Za-z0-9_.:/@=+-]*) refuse ;;
    esac
    after=${rest#"'$word' "}
    [ "$after" != "$rest" ] || refuse
    set -- "$@" "$word"
    rest=$after
  done

  [ $# -ge 4 ] && [ "$1 $3" = 'ocean-gate --requester' ] || refuse
  name=$2 who=$4
  shift 4
  case $name in
    status | leave) [ $# -eq 0 ] || refuse ;;
    -* | *[!a-z0-9_-]*) refuse ;;
  esac
  case $name in
    status)
      log "status $who"
      status
      ;;
    leave)
      [ "$who" = owner ] || refuse
      log "leave $who"
      leave
      ;;
    *) run "$@" ;;
  esac
}

log() {
  echo "$(date -u +%Y-%m-%dT%H:%M:%SZ) $*" >>"$here/log"
}

refuse() {
  log refused
  echo '{"error":"refused"}'
  exit 1
}

run() {
  file=$here/actions/$name
  mine d "$here" && mine d "$here/actions" && mine f "$file" && [ -x "$file" ] || refuse
  log "run $name $who $*" || exit 1
  if [ "$(grep -c "^$(date -u +%Y-%m-%d)T[^ ]* run " "$here/log")" -gt 50 ]; then
    echo '{"error":"daily_limit"}'
    exit 1
  fi
  export OCEAN_REQUESTER="$who"
  exec "$file" "$@"
}

# Whether $2 is a folder (d) or plain file (f) of this user that nobody else can change.
mine() {
  [ -n "$(find "$2" -prune -type "$1" -user "$(id -u)" ! -perm -020 ! -perm -002 2>/dev/null)" ]
}

status() {
  disk=$(df -Pk / | awk 'NR == 2 { printf "%.1f", $(NF - 2) / 1048576 }')
  if [ -r /proc/meminfo ]; then
    memory=$(awk '/^MemAvailable/ { printf "%.1f", $2 / 1048576 }' /proc/meminfo)
    uptime=$(awk '{ printf "%d", $1 / 3600 }' /proc/uptime)
  else
    memory=$(vm_stat | awk '/page size/ { size = $8 }
      /^Pages (free|inactive|speculative)/ { pages += $NF }
      END { printf "%.1f", pages * size / 1073741824 }')
    booted=$(sysctl -n kern.boottime | awk '{ print $4 + 0 }')
    uptime=$((($(date +%s) - booted) / 3600))
  fi
  printf '{"disk_free_gb":%s,"memory_free_gb":%s,"uptime_hours":%s}\n' \
    "${disk:-null}" "${memory:-null}" "${uptime:-null}"
}

# Take the line with this id out of authorized_keys, and then the gate, unless
# another line starts it. Scripts in actions stay.
leave() {
  case $id in
    '' | *[!a-z0-9-]*) refuse ;;
  esac
  keys=$HOME/.ssh/authorized_keys
  at=$(awk -v end=" ocean-$id" \
    'substr($0, length($0) - length(end) + 1) == end { print NR; exit }' "$keys" 2>/dev/null)
  if [ -n "$at" ] && ! without_line; then
    rm -f "$keys.$id"
    echo '{"error":"line_not_removed"}'
    exit 1
  fi
  if ! grep -qF "$here/gate" "$keys" 2>/dev/null; then
    rm -f "$here/gate" "$here/gate.new" "$here/log"
    rmdir "$here/actions" "$here" 2>/dev/null
  fi
  echo '{"left":true}'
  exit 0
}

# Every other byte of the file stays as it is, also a missing end of the last line.
without_line() {
  [ ! -L "$keys" ] && cp -p "$keys" "$keys.$id" && {
    { [ "$at" -eq 1 ] || head -n $((at - 1)) "$keys"; } && tail -n +$((at + 1)) "$keys"
  } >"$keys.$id" && mv -f "$keys.$id" "$keys"
}

umask 077
export LC_ALL=C PATH=/usr/bin:/bin:/usr/sbin:/sbin
here=$HOME/.ocean-gate
main "$@"
