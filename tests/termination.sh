#!/bin/sh
# Disposable VM only. All memory loads are inside private, bounded cgroups.
set -eu
tera=$1
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
base=$work/base
mkdir -p "$base/bin" "$base/proc" "$base/data"
cp "$2" "$base/bin/busybox"
echo original > "$base/data/value"
echo +memory > /sys/fs/cgroup/cgroup.subtree_control
run() { "$tera" scenario "$@"; }
cp /tests/termination.json "$work/load"
run check "$work/load"
cat > "$base/load" <<'SH'
echo started
echo temporary > /data/value
busybox sleep 0.4
exec busybox awk 'BEGIN {s="abcd";for(i=0;i<23;i++)s=s s;print length(s)}'
SH
run test "$base" "$work/load" "$work/out" > /dev/null || { find "$work/out" -name result.json -exec cat {} \;; exit 1; }
for id in 0001 0002 0003 0004; do grep -qx started "$work/out/$id/stdout"; done
grep -qx 33554432 "$work/out/0001/stdout"
grep -Eq '"oom_kill":[1-9]' "$work/out/0002/observation.json"
grep -q '"injected":true' "$work/out/0003/observation.json"
grep -q 'deadline exceeded' "$work/out/0004/stderr"
run compare "$work/out" "$work/out" | grep -q '"equal":true'
# Exit 137 by choice: neither fault fired, despite the same numeric status.
echo 'exit 137' > "$base/load"
code=0;run test "$base" "$work/load" "$work/miss" >/dev/null || code=$?
[ "$code" = 1 ]
for id in 0002 0003; do
    grep -q '"matched":false' "$work/miss/$id/result.json"
    grep -q '"signal":null' "$work/miss/$id/observation.json"
    cat "$work/out/$id/observation.json";echo
done
run compare "$work/miss" "$work/miss" | grep -q '"equal":true'
# A real deadline before OOM is a valid failed trial. A changed status or
# impossible observation is a corrupt report even if matched stays false.
echo 'exec busybox sleep 2' > "$base/load"
echo '{"count":1,"parallel":1,"cases":[{"command":["/bin/busybox","sh","/load"],"config":{"timeout_ms":150,"limits":{"memory_bytes":8388608}},"termination":{"kind":"oom"},"expect":{"exit":137}}]}' > "$work/timeout"
code=0; run test "$base" "$work/timeout" "$work/late" >/dev/null || code=$?
[ "$code" = 1 ]
grep -q '"timed_out":true' "$work/late/0001/observation.json"
grep -q '"exit":124' "$work/late/0001/result.json"
run compare "$work/late" "$work/late" | grep -q '"equal":true'
invalid=0
for field in deadline signal unknown missing injection; do
    source=late; id=0001; files='observation.json result.json'
    case "$field" in
        deadline) files=result.json; edit='s/"exit":124/"exit":137/' ;;
        signal) source=miss; id=0003; edit='s/"signal":null/"signal":15/' ;;
        unknown) edit='s/"oom_kill":0/"oom_kill":null/' ;;
        missing) edit='s/"signal":9,//' ;;
        injection) edit='s/"injected":false/"injected":true/' ;;
    esac
    cp -a "$work/$source" "$work/$field-copy"
    for file in $files; do
        sed -i "$edit" "$work/$field-copy/$id/$file"
        if cmp -s "$work/$source/$id/$file" "$work/$field-copy/$id/$file"; then exit 1; fi
    done
    code=0; run compare "$work/$field-copy" "$work/$field-copy" > "$work/diff" 2> "$work/error" || code=$?
    echo "termination mismatch $field: compare=$code"
    if [ "$code" != 2 ] || [ -s "$work/diff" ]; then invalid=1; fi
done
[ "$invalid" = 0 ]
grep -qx original "$base/data/value"
[ -z "$(find "$work" -name .branch)" ]
[ -z "$(find /sys/fs/cgroup -name 'conc-*' -type d)" ]
if grep -Fq "$work/" /proc/self/mountinfo; then exit 1; fi
echo 'termination: successful peer, cgroup OOM, targeted SIGKILL, deadline, voluntary 137 rejected, base and cleanup: OK'
