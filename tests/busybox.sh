#!/bin/sh
# Run as root in a disposable Linux VM with a statically linked BusyBox.
set -eu
conc=${1:-target/debug/terra}
busybox=${2:-/bin/busybox}
root=$(mktemp -d)
runner=
cleanup() {
    if [ -n "$runner" ]; then
        kill -KILL "$runner" 2>/dev/null || :
        wait "$runner" 2>/dev/null || :
    fi
    rm -rf "$root"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
mkdir "$root/bin"
cp "$busybox" "$root/bin/busybox"

run() { "$conc" run "$root" -- "$@"; }
expect_status() {
    expected=$1
    shift
    status=0
    "$@" || status=$?
    if [ "$status" != "$expected" ]; then
        echo "expected exit $expected, got $status" >&2
        exit 1
    fi
}

expect_status 125 run /bin/busybox true
mkdir "$root/proc"
# No shell is installed in the rootfs yet.
[ "$(run /bin/busybox echo 'a b' --help)" = 'a b --help' ]
expect_status 127 run /bin/sh
ln -s busybox "$root/bin/sh"
# An executable text file without a shebang must not implicitly run via sh.
echo 'exit 0' > "$root/bin/plain"
chmod +x "$root/bin/plain"
expect_status 126 run /bin/plain
hostname_before=$(hostname)
export CONC_HOST_ONLY=secret
run /bin/sh -ec '
    [ "$$" = 1 ]
    set -- /proc/[0-9]*
    [ "$#" = 1 ] && [ "$1" = /proc/1 ] || exit 1
    [ -z "${CONC_HOST_ONLY:-}" ]
    [ -e /bin/plain ]
    busybox hostname conc-test
    [ "$(busybox hostname)" = conc-test ]
    busybox ps
    busybox ls /
'
[ "$(hostname)" = "$hostname_before" ]
expect_status 37 run /bin/sh -c 'exit 37'

# Signal only the supervisor: PID 1 must receive the forwarded signal.
"$conc" run "$root" -- /bin/sh -c 'trap "exit 43" TERM; : > /ready; busybox sleep 2; exit 99' &
runner=$!
i=0
while [ ! -f "$root/ready" ]; do
    i=$((i + 1))
    [ "$i" -lt 100 ] || exit 1
    sleep 0.05
done
child=$(cat "/proc/$runner/task/$runner/children")
set -- $child
[ "$#" = 1 ] && [ "$1" -gt 1 ] || exit 1
[ "$root" -ef "/proc/$1/root" ]
for ns in pid uts mnt ipc; do
    [ "$(readlink /proc/$$/ns/$ns)" != "$(readlink /proc/$1/ns/$ns)" ]
done
kill -TERM "$runner"
expect_status 43 wait "$runner"
runner=
[ ! -e "/proc/$1" ]
[ ! -e "$root/proc/1" ]
if grep -F " $root" /proc/self/mountinfo; then exit 1; fi
echo 'BusyBox isolation, direct exec, exit status, signal forwarding and cleanup: OK'
