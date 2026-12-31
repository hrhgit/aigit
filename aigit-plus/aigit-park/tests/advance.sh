# Run in the wrapper itself: PPID is the park worker, even on a reused stream.
crash() {
    printf '%s' "$stage" > "$root/crashed"
    kill -KILL "$PPID"
    exit 0
}

wait_for_go() {
    remaining=2000
    while [ ! -f "$1/go" ] && [ "$remaining" -gt 0 ]; do
        remaining=$((remaining - 1))
        sleep 0.01
    done
    [ -f "$1/go" ] || exit 1
}

case " $* " in
    *" request "*) ;;
    *" hold --release "*) "$real" "$@"; [ "$stage" != release ] || crash; exit 0 ;;
    *" hold park-"*) "$real" "$@"; [ "$stage" != hold ] || crash; exit 0 ;;
    *" test repair-close "*) "$real" "$@"; [ "$stage" != repair-close ] || crash; exit 0 ;;
    *" test repair-open "*) "$real" "$@"; [ "$stage" != repair-open ] || crash; exit 0 ;;
    *" publish --catch-up "*) "$real" "$@"; [ "$stage" != catch-up ] || crash; exit 0 ;;
    *) exec "$real" "$@" ;;
esac

forward() {
    printf '%s\n' "$request" | "$real" "$@"
}

while IFS= read -r request || [ -n "$request" ]; do
    case "$request" in
        *'"op":"advance"'*) ;;
        *) forward "$@"; continue ;;
    esac
    case "$stage" in
        race)
            if mkdir "$root/gate" 2>/dev/null; then
                printf '%s' "$request" > "$root/gate/candidate"
                wait_for_go "$root/gate"
                status=0
                forward "$@" > "$root/gate/result" || status=$?
                git rev-parse refs/aigit/main > "$root/gate/main-after"
                cat "$root/gate/result"
                [ "$status" = 0 ] || exit "$status"
                continue
            fi ;;
        interrupted)
            printf '%s' "$request" > "$root/request"
            kill -KILL "$PPID"
            wait_for_go "$root"
            forward "$@" > "$root/response"
            exit 0 ;;
        delayed)
            printf '%s' "$request" > "$root/delayed"
            crash ;;
        *-before-advance) crash ;;
        *-after-advance)
            forward "$@" > "$root/response"
            crash ;;
        undelivered|lost)
            printf '%s\n' "$request" >> "$root/advances"
            if [ "$stage" = lost ]; then
                forward "$@" >> "$root/answers"
            fi
            exit 0 ;;
    esac
    forward "$@"
done
