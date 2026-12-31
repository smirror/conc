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

# A runtime failure and a voluntary app exit can have the same shell status.
cat > "$work/voluntary" <<'JSON'
{"count":1,"parallel":1,"cases":[{"command":["/bin/busybox","sh","-c","exit 125"],"config":{"timeout_ms":2000},"expect":{"exit":0}}]}
JSON
sed 's/"timeout_ms":2000/"timeout_ms":2000,"access":{"execute":["\/bin"],"read":["\/missing"]}/' "$work/voluntary" > "$work/setup"
for suffix in a b; do
    code=0; run test "$base" "$work/setup" "$work/setup-$suffix" > /dev/null 2> "$work/error" || code=$?
    [ "$code" = 125 ] && [ ! -e "$work/setup-$suffix/summary.json" ] || exit 1
    grep -Fq 'execution not confirmed (supervisor exit 125)' "$work/setup-$suffix/0001/result.json"
    grep -q '"cleanup_ok":true' "$work/setup-$suffix/0001/result.json"
    grep -q 'No such file or directory' "$work/setup-$suffix/0001/stderr"
    code=0; run test "$base" "$work/voluntary" "$work/app-$suffix" > /dev/null || code=$?
    [ "$code" = 1 ]
    grep -q '"executed":true' "$work/app-$suffix/0001/result.json"
    grep -q '"exit":125' "$work/app-$suffix/0001/result.json"
done
code=0; run compare "$work/setup-a" "$work/setup-b" > "$work/diff" 2> "$work/error" || code=$?
[ "$code" = 2 ] && [ ! -s "$work/diff" ] || exit 1
run compare "$work/app-a" "$work/app-b" | grep -q '"equal":true'
sed -i 's/"executed":true/"executed":false/' "$work/app-b/0001/result.json"
code=0; run compare "$work/app-a" "$work/app-b" > "$work/diff" 2> "$work/error" || code=$?
[ "$code" = 2 ]
echo 'termination: setup 125 incomplete, app 125 completed mismatch, altered evidence refused: OK'

# A failed exec cannot become an injected termination, even with the shortest timer.
printf 'not executable format\n' > "$base/bin/bad"
chmod +x "$base/bin/bad"
cat > "$work/fast" <<'JSON'
{"count":10,"parallel":1,"cases":[{"command":["/bin/busybox","sleep","1"],"config":{"access":{"execute":["/bin"]},"timeout_ms":2000},"termination":{"kind":"kill","after_ms":1},"expect":{"exit":137}}]}
JSON
run test "$base" "$work/fast" "$work/fast-out" > /dev/null
sed 's|/bin/busybox|/bin/bad|' "$work/fast" > "$work/bad"
code=0; run test "$base" "$work/bad" "$work/failed-exec" > /dev/null 2> "$work/error" || code=$?
[ "$code" = 125 ] && [ ! -e "$work/failed-exec/0001/observation.json" ] || exit 1
grep -q 'execution not confirmed (supervisor exit 126)' "$work/failed-exec/0001/result.json"
echo 'termination: 10 post-exec 1 ms injections and failed exec control: OK'

# A delayed, internal readiness probe keeps the workload behind the launch
# gate. Wait for its helper instead of guessing how long setup takes.
cat > "$work/probe" <<'JSON'
{"timeout_ms":4000,"service":{"port":9000,"delay_ms":1100},"access":{"execute":["/bin"]}}
JSON
for sig in TERM INT; do
    "$tera" run "$base" --config "$work/probe" --audit "$work/audit-$sig" -- /bin/busybox echo unexpected > "$work/stdout" 2> "$work/error" &
    runner=$!
    i=0
    while :; do
        set -- $(cat "/proc/$runner/task/$runner/children")
        if [ "$#" = 1 ] && grep -q '[0-9]' "/proc/$1/task/$1/children"; then child=$1; break; fi
        i=$((i+1)); [ "$i" -lt 100 ] || exit 1
        sleep 0.005
    done
    kill -"$sig" "$runner"
    code=0; wait "$runner" || code=$?
    case $sig in TERM) [ "$code" = 143 ];; INT) [ "$code" = 130 ];; esac
    grep -q 'startup cancelled' "$work/error"
    [ ! -e "/proc/$child" ] && [ ! -s "$work/stdout" ] && [ ! -s "$work/audit-$sig" ] || exit 1
    echo "termination: $sig during setup, exit $code, no workload, reaped: OK"
done
[ -z "$(find "$work" -name .branch)" ]
if grep -Fq "$work/" /proc/self/mountinfo; then exit 1; fi
