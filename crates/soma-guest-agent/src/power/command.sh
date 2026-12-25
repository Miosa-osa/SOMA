#!/bin/sh
# poweroff, reboot, halt and shutdown on a SOMA instance, which has no systemd: each asks PID 1.
# Every one of them acts at once, so what asks for anything else is refused and not guessed at.
name="$(basename "$0")"
usage="usage: poweroff | reboot | halt | shutdown [-h|-P|-H|-r] [now]"
refuse() {
  echo "$name: $1 is not supported here, nothing was shut down" >&2
  echo "$usage" >&2
  exit 1
}
case "$name" in
  reboot|halt) action="$name" ;;
  *) action=poweroff ;;
esac
for argument in "$@"; do
  case "$name $argument" in
    *" --help") echo "$usage"; exit 0 ;;
    "shutdown -r"|"shutdown --reboot"|*" --reboot") action=reboot ;;
    "shutdown -H"|*" --halt") action=halt ;;
    "shutdown -h"|"shutdown -P"|*" -p"|*" --poweroff") action=poweroff ;;
    "shutdown now"|"shutdown +0") break ;; # What follows the time is a message to the users.
    "shutdown "*) refuse "$argument" ;;
    *" -f"|*" --force"|*" -n"|*" --no-sync"|*" -d"|*" --no-wtmp"|*" --no-wall") ;;
    *) refuse "$argument" ;;
  esac
done
exec /usr/local/sbin/miosa-power "$action"
