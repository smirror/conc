#!/bin/sh
# Only inside the disposable Linux VM. Change ancestor limits, not the suite.
set -eu
tera=$1
work=$(mktemp -d)
parent=/sys/fs/cgroup/tera-audit
mkdir "$parent"
trap 'rm -rf "$work"; rmdir "$parent"' EXIT
echo +memory > /sys/fs/cgroup/cgroup.subtree_control
echo +memory > "$parent/cgroup.subtree_control"
base=$work/base
mkdir -p "$base/bin" "$base/proc" "$base/input"
cp "$2" "$base/bin/busybox"
echo ok > "$base/input/file"
run() { "$tera" scenario "$@"; }
expect() {
    want=$1; shift
    code=0
    run "$@" > "$work/result" 2> "$work/err" || code=$?
    if [ "$code" != "$want" ]; then cat "$work/result" "$work/err"; exit 1; fi
}
clean() {
    [ -z "$(find "$parent" -mindepth 1 -type d)" ]
    [ -z "$(find "$work" -name .branch)" ]
    if grep -Fq "$work/" /proc/self/mountinfo; then exit 1; fi
    pid=$(sed -n 's/.*"host_pid":\([0-9]*\).*/\1/p' "$1/0001/audit.json")
    [ -n "$pid" ] && [ ! -e "/proc/$pid" ]
}
# Run the documented example verbatim, including the actual ENOSPC cause.
mkdir -p "$work/demo/bin" "$work/demo/proc" "$work/demo/scratch"
cp "$2" "$work/demo/bin/busybox"
dd if=/dev/zero of="$work/demo/input" bs=1024 count=128 2>/dev/null
for report in before after; do
    run test "$work/demo" /tests/scratch.json "$work/$report" > /dev/null
    grep -q 'No space left on device' "$work/$report/0002/stderr"
done
run compare "$work/before" "$work/after" | grep -q '"equal":true'
echo 'scratch.json: successful copy + ENOSPC, repeat equal: OK'
cat > "$work/suite" <<JSON
{"count":1,"parallel":1,"cases":[{"name":"read","audit":true,
 "command":["/bin/busybox","sh","-ec","echo started; busybox grep -qx ok /input/file"],
 "config":{"timeout_ms":2000,"limits":{"parent":"$parent","memory_bytes":67108864},"access":{"read":["/input"],"execute":["/bin"]}},
 "expect":{"exit":0}}]}
JSON
run check "$work/suite"
for id in first same; do
    run test "$base" "$work/suite" "$work/$id"
    clean "$work/$id"
    grep -qx started "$work/$id/0001/stdout"
    grep -Fq '"CapEff":{"observed":"0000000000000000"' "$work/$id/0001/result.json"
done
run compare "$work/first" "$work/same" | grep -q '"equal":true'
# Only the parent's memory ceiling changes. A failed audit must block exec.
echo 33554432 > "$parent/memory.max"
expect 1 test "$base" "$work/suite" "$work/restricted"
clean "$work/restricted"
[ ! -s "$work/restricted/0001/stdout" ]
grep -Fq '"exit":125' "$work/restricted/0001/result.json"
grep -Fq "$parent/memory.max" "$work/restricted/0001/audit.json"
expect 1 compare "$work/first" "$work/restricted"
grep -F '"kind":"environment_changed"' "$work/result"
grep -Fq '"observed":"33554432","requested":"67108864"' "$work/result"
grep -Fq '"regressions":0' "$work/result"
expect 2 compare --regressions-only "$work/first" "$work/restricted"
echo max > "$parent/memory.max"
chmod 000 "$base/input/file"
expect 1 test "$base" "$work/suite" "$work/unknown"
clean "$work/unknown"
[ ! -s "$work/unknown/0001/stdout" ]
expect 1 compare "$work/first" "$work/unknown"
grep -Fq '"kind":"audit_unknown"' "$work/result"
grep -Fq '"property":"access.read"' "$work/result"
expect 2 compare --regressions-only "$work/unknown" "$work/unknown"
chmod 644 "$base/input/file"
echo bad > "$base/input/file"
expect 1 test "$base" "$work/suite" "$work/app"
grep -qx started "$work/app/0001/stdout"
expect 1 compare --regressions-only "$work/first" "$work/app"
grep -Fq '"kind":"regression"' "$work/result"
printf ' ' >> "$work/app/0001/audit.json"
expect 2 compare "$work/first" "$work/app"
for rule in 's/"audit":true/"audit":null/' 's/"audit":true/"audit":true,"record":{"seconds":1,"byte":1}/' 's/"config":{/"config":{"service":{"port":9000,"delay_ms":5},/'; do
    sed "$rule" "$work/suite" > "$work/bad"
    expect 2 check "$work/bad"
    grep -q 'audit' "$work/err"
    expect 2 test "$base" "$work/bad" "$work/rejected"
    [ ! -e "$work/rejected" ]
done
# Wait for a marker after exec, then signal only the coordinator. It must
# reap the active batch and discard the mount before reporting interruption.
sed 's/busybox grep -qx ok \/input\/file/busybox sleep 8/;s/2000/800/;s/"exit":0/"exit":124/' "$work/suite" > "$work/slow"
run test "$base" "$work/slow" "$work/timeout"
grep -qx started "$work/timeout/0001/stdout"
clean "$work/timeout"
"$tera" scenario test "$base" "$work/slow" "$work/interrupt" > "$work/log" 2>&1 &
coordinator=$!
for i in $(seq 1 100); do
    [ ! -s "$work/interrupt/0001/stdout" ] || break
    sleep 0.005
done
grep -qx started "$work/interrupt/0001/stdout"
kill -TERM "$coordinator"
code=0; wait "$coordinator" || code=$?
[ "$code" = 125 ]
grep -q 'trials interrupted' "$work/log"
[ ! -e "$work/interrupt/summary.json" ]
clean "$work/interrupt"
echo 'scenario audit: pid independence, parent limit, unknown, exec gate, regression, corruption, timeout and interrupt cleanup: OK'
