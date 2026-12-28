#!/bin/sh
set -eu
conc=$1
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root=$work/root
mkdir -p "$root/proc" "$root/scratch"
cp "$2" "$root/busybox"
dd if=/dev/zero of="$root/input" bs=1024 count=128 2>/dev/null
run() {
    echo "$1" > "$work/config"
    shift
    "$conc" run "$root" --config "$work/config" -- /busybox "$@"
}
# Same binary, initial state and input. Only scratch capacity changes.
save='echo original > /scratch/data
if /busybox cp /input /scratch/new; then
    /busybox mv /scratch/new /scratch/data
    /busybox cmp /input /scratch/data || exit 8
    echo saved
else
    /busybox cat /scratch/data
    exit 7
fi'
[ "$(run '{"scratch_bytes":1048576}' sh -ec "$save")" = saved ]
status=0
run '{"scratch_bytes":65536}' sh -ec "$save" > "$work/result" 2> "$work/error" || status=$?
[ "$status" = 7 ]
grep -F 'No space left on device' "$work/error"
grep -x original "$work/result"
[ ! -e "$root/scratch/data" ]
echo 'ENOSPC and original data preservation: OK'

http=http://127.0.0.1:8080/
start=$(cut -d' ' -f1 /proc/uptime)
[ "$(run '{"service":{"port":8080,"delay_ms":200}}' wget -O - -q "$http")" = ok ]
awk -v start="$start" '{print "delayed response (s):",$1-start; exit ($1-start < 0.19)}' /proc/uptime
status=0
run '{"service":{"port":8080,"disconnect":true}}' wget -O - "$http" > "$work/out" 2> "$work/error" || status=$?
[ "$status" = 1 ] && [ ! -s "$work/out" ] || exit 1
grep -E 'closed|reset|error getting response|bad response' "$work/error"
run '{"service":{"port":8080,"dns":true},"timeout_ms":3000}' nslookup -type=A conc.test 127.0.0.1 > "$work/dns"
grep -A1 'Name:.*conc.test' "$work/dns" | grep '127.0.0.1'
echo 'isolated delay, disconnect and DNS: OK'

echo +memory > /sys/fs/cgroup/cgroup.subtree_control
status=0
run '{"limits":{"memory_bytes":8388608},"timeout_ms":3000}' awk 'BEGIN {s="abcd";for(i=0;i<23;i++)s=s s;print length(s)}' || status=$?
[ "$status" = 137 ]
status=0
run '{"timeout_ms":100}' sleep 10 2> "$work/error" || status=$?
[ "$status" = 124 ]
grep 'deadline exceeded' "$work/error"
echo 'bounded memory and process termination: OK'
