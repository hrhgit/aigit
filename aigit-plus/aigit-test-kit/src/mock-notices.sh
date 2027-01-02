#!/bin/sh
case "$1" in
    whoami) echo '{"ok":true,"agent":null}'; exit 0 ;;
    files) echo '{"ok":true,"files":[]}'; exit 0 ;;
    sessions) printf '{"ok":true,"sessions":[{"session":"claude/test","dir":"%s","phase":"busy","last":1}]}\n' "$PWD"; exit 0 ;;
    messages) echo '{"ok":true,"messages":[]}'; exit 0 ;;
    say|recall) test "$2" = --input || exit 1 ;;
    *) exit 1 ;;
esac
stdin=$(cat)
# HOOK
printf '{"ok":true,"protocol":1,"results":['
sep=''
marker='"key":"'
while test "${stdin#*"$marker"}" != "$stdin"; do
    stdin=${stdin#*"$marker"}
    key=${stdin%%\"*}
    printf '%s{"ok":true,"key":"%s"}' "$sep" "$key"
    sep=,
done
echo ']}'
