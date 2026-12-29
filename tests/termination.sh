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
cat > "$work/load" <<'JSON'
{"count":1,"parallel":2,"cases":[
 {"command":["/bin/busybox","sh","/load"],"config":{"timeout_ms":5000,"limits":{"memory_bytes":134217728}},"expect":{"exit":0}},
 {"command":["/bin/busybox","sh","/load"],"termination":{"kind":"oom"},"config":{"timeout_ms":5000,"limits":{"memory_bytes":8388608}},"expect":{"exit":137}},
 {"command":["/bin/busybox","sh","/load"],"termination":{"kind":"kill","after_ms":100},"config":{"timeout_ms":5000,"limits":{"memory_bytes":134217728}},"expect":{"exit":137}},
 {"command":["/bin/busybox","sh","/load"],"config":{"timeout_ms":100,"limits":{"memory_bytes":134217728}},"expect":{"exit":124}}
]}
JSON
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
grep -qx original "$base/data/value"
[ -z "$(find "$work" -name .branch)" ]
[ -z "$(find /sys/fs/cgroup -name 'conc-*' -type d)" ]
if grep -Fq "$work/" /proc/self/mountinfo; then exit 1; fi
echo 'termination: successful peer, cgroup OOM, targeted SIGKILL, deadline, voluntary 137 rejected, base and cleanup: OK'
