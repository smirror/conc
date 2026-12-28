#!/bin/sh
# Guest only: exercise missing authority and invisible namespace support.
set -eu
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir "$root/proc"
chmod 755 "$root"
cp "$2" "$root/busybox"
check_rejected() {
    needle=$1; shift
    result=0
    "$@" > "$root/message" 2>&1 || result=$?
    cat "$root/message"
    [ "$result" -eq 125 ]
    grep -q "$needle" "$root/message"
}
check_rejected CAP_SYS_ADMIN su nobody -s /bin/sh -c "$1 run $root -- /busybox true"
check_rejected 'cannot inspect pid namespace' unshare -m sh -ec '
    mount --make-rprivate /
    mount -t tmpfs tmpfs /proc
    exec "$1" run "$2" -- /busybox true
' sh "$1" "$root"
echo 'Preflight rejection before execution: OK'
