#!/bin/sh
# Disposable VM only. All memory loads are inside private, bounded cgroups.
set -eu
terra=$1
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
base=$work/base
mkdir -p "$base/bin" "$base/proc" "$base/data"
cp "$2" "$base/bin/busybox"
echo original > "$base/data/value"
echo +memory > /sys/fs/cgroup/cgroup.subtree_control
run() { "$terra" scenario "$@"; }
journal() (
    code=0; "$terra" inspect "$1" > "$work/inspect" || code=$?
    [ "$code" = "$2" ]
    grep -q "\"complete\":$3" "$work/inspect"
    code=0; "$terra" export "$1" --format jsonl > "$work/events" || code=$?
    [ "$code" = "$2" ]
)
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
journal "$work/late" 0 true
grep -q '"stage":"stop".*"outcome":"timeout"' "$work/events"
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
journal "$work/setup-a" 1 false
grep -q '"stage":"cleanup".*"outcome":"ok"' "$work/events"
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
journal "$work/failed-exec" 1 false
reject_journal() (
    report=$1
    for action in inspect export; do
        set -- "$action" "$report"
        if [ "$action" = export ]; then set -- "$@" --format jsonl; fi
        code=0; "$terra" "$@" > "$work/partial" 2> "$work/error" || code=$?
        [ "$code" = 2 ] && [ ! -s "$work/partial" ] && [ -s "$work/error" ] || exit 1
    done
)
cp -a "$work/failed-exec" "$work/damaged-exec"
printf x >> "$work/damaged-exec/0001/stderr"
reject_journal "$work/damaged-exec"
grep -q '"stage":"execute".*"missing":"execution_unconfirmed"' "$work/events"
grep -q '"stage":"stop"' "$work/events"
if grep -q '"stage":"stop".*"exit":' "$work/events"; then exit 1; fi
echo 'termination: 10 post-exec 1 ms injections and failed exec control: OK'

# A delayed, internal readiness probe keeps the workload behind the launch
# gate. Wait for its helper instead of guessing how long setup takes.
cat > "$work/probe" <<'JSON'
{"timeout_ms":4000,"service":{"port":9000,"delay_ms":1100},"access":{"execute":["/bin"]}}
JSON
for sig in TERM INT; do
    "$terra" run "$base" --config "$work/probe" --audit "$work/audit-$sig" -- /bin/busybox echo unexpected > "$work/stdout" 2> "$work/error" &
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

# Normal scenario runs: stop one worker's supervisor, not its workload.
cat > "$work/single" <<'JSON'
{"count":1,"parallel":1,"cases":[{"command":["/bin/busybox","sh","-c","echo ready; busybox sleep 0.5"],"config":{"timeout_ms":2000,"limits":{"memory_bytes":16777216}},"expect":{"exit":0}}]}
JSON
sed 's/"count":1,"parallel":1/"count":2,"parallel":2/;s/"sh","-c"/"setsid","\/bin\/busybox","sh","-c"/' "$work/single" > "$work/pair"
# The uninterrupted single-worker retry confirms a voluntary target exit 127.
sed -i 's/sleep 0.5"/sleep 0.5; exit 127"/' "$work/single"
stop_confirmed() {
    kill -STOP "$1"
    i=0
    until grep -q '^State:.*T (stopped)' "/proc/$1/status"; do
        i=$((i+1)); [ "$i" -lt 50 ] || exit 1
        sleep 0.01
    done
}
scenario_clean() {
    [ -z "$(find "$1" -name .branch)" ]
    if grep -Fq "$1/" /proc/self/mountinfo; then exit 1; fi
    [ -z "$(find /sys/fs/cgroup -name 'conc-*' -type d)" ]
}
stopped_trial() (
    "$terra" scenario test "$base" "$suite" "$out" > /dev/null 2> "$work/error" &
    coordinator=$!
    supervisor= pids=
    trap 'kill -KILL "$coordinator" $pids 2>/dev/null || :' EXIT
    set -- $ids
    workers=$#
    for id do
        i=0
        until grep -qx ready "$out/$id/stdout" 2>/dev/null; do
            i=$((i+1)); [ "$i" -lt 200 ] || exit 1
            sleep 0.01
        done
    done
    # Freeze all coordinator threads so STOP can be observed and the optional
    # interrupt queued before either worker can react. Match by trial stdout.
    stop_confirmed "$coordinator"
    set -- $(cat /proc/"$coordinator"/task/*/children)
    [ "$#" = "$workers" ]
    for pid do
        set -- $(cat /proc/"$pid"/task/*/children)
        [ "$#" = 1 ]
        pids="$pids $pid $1"
        if [ "$(readlink "/proc/$pid/fd/1")" = "$out/0001/stdout" ]; then
            supervisor=$pid workload=$1
        fi
    done
    [ -n "$supervisor" ]
    stop_confirmed "$supervisor"
    if [ "$sig" = STOP ]; then
        # The workload has left the supervisor's group; group-only waits are insufficient.
        [ "$(awk '{print $5}' "/proc/$workload/stat")" != "$supervisor" ]
    fi
    read -r start rest </proc/uptime
    grep -Fq " $out/0001/.branch/merged " /proc/self/mountinfo
    grep -qx "0::/conc-$supervisor" "/proc/$workload/cgroup"
    grep -qx 16777216 "/sys/fs/cgroup/conc-$supervisor/memory.max"
    if [ "$sig" != STOP ]; then kill -"$sig" "$coordinator"; fi
    kill -CONT "$coordinator"
    i=0
    while [ -d "/proc/$coordinator" ] && ! grep -q '^State:.*Z' "/proc/$coordinator/status" 2>/dev/null; do
        i=$((i+1)); [ "$i" -lt 100 ] || exit 1
        sleep 0.05
    done
    code=0; wait "$coordinator" || code=$?
    for pid in $pids; do [ ! -e "/proc/$pid" ]; done
    trap - EXIT
    [ "$code" = 125 ]
    [ ! -e "$out/summary.json" ]
    result=$out/0001/result.json
    grep -q '"trial_error":"[^"]*supervisor stopped' "$result"
    grep -q '"cleanup_ok":true' "$result"
    grep -q '"matched":false' "$result"
    if [ "$sig" = STOP ]; then
        grep -q '"matched":true' "$out/0002/result.json"
        grep -q '"exit":0' "$out/0002/result.json"
        journal "$out" 1 false
        for artifact in stdout stderr config.json; do
            cp -a "$out" "$work/damaged-$artifact"
            printf x >> "$work/damaged-$artifact/0002/$artifact"
            reject_journal "$work/damaged-$artifact"
        done
    else
        grep -q '"trial_error":"[^"]*trials interrupted' "$result"
        journal "$out" 1 false
        grep -Eq '"missing":"(interrupted|supervisor_stopped)"' "$work/events"
    fi
    scenario_clean "$out"
    awk -v start="$start" -v signal="$sig" '{print "scenario stop " signal ": cleanup confirmed in " ($1-start) "s"}' /proc/uptime
    code=0; run compare "$out" "$out" > "$work/diff" 2> "$work/error" || code=$?
    [ "$code" = 2 ] && [ ! -s "$work/diff" ] || exit 1
)
for sig in STOP TERM INT; do
    suite=$work/single ids=0001
    if [ "$sig" = STOP ]; then suite=$work/pair ids='0001 0002'; fi
    out=$work/stopped-$sig
    stopped_trial
    retry=$work/retry-$sig
    code=0; run test "$base" "$suite" "$retry" > /dev/null || code=$?
    if [ "$sig" = STOP ]; then [ "$code" = 0 ]; else [ "$code" = 1 ]; fi
    run compare "$retry" "$retry" | grep -q '"equal":true'
    scenario_clean "$retry"
done
journal "$work/retry-INT" 0 true
grep -q '"stage":"execute".*"outcome":"ok"' "$work/events"
grep -Eq '"stage":"stop".*"exit":127[,}]' "$work/events"
echo 'termination: stopped scenario supervisor, parallel peer, pending TERM/INT, cleanup and retries: OK'
