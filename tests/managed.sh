#!/bin/sh
# Disposable Linux guest only. Keep private evidence off the console.
set -eu
terra=$1
work=$(mktemp -d)
trap 'if [ $? = 0 ]; then rm -rf "$work"; else echo "managed diagnostics: $work" >&2; fi' EXIT
base=$work/base
reports=$work/reports
mkdir -m 700 "$reports"
mkdir -p "$base/bin" "$base/proc" "$base/input" "$base/out"
cp "$2" "$base/bin/busybox"
echo source > "$base/input/file"
echo '+cpu +memory +pids' > /sys/fs/cgroup/cgroup.subtree_control
export TERA_MANAGED=$work/settings MANAGED_SECRET=private-canary
settings() {
    cat > "$TERA_MANAGED" <<JSON
{"format_version":1,"base":"$base","reports":"$reports","programs":{"demo":"/bin/busybox"},
 "config":{"timeout_ms":3000,"limits":{"memory_bytes":67108864,"pids":32,"cpu_quota_us":50000},
 "access":{"read":["/input"],"write":["/out"],"execute":["/bin"]}$2},"network":{$1}}
JSON
    chmod 600 "$TERA_MANAGED"
}
off='"external":false,"loopback":false'
local_only='"external":false,"loopback":true'
settings "$off" ''
cat > "$base/bin/test" <<'SH'
set -eu
[ -z "${MANAGED_SECRET+x}${TERA_MANAGED+x}" ]
[ "$(busybox cat /input/file)" = source ]
if (echo bad > /input/file) 2>/out/refusal; then exit 1; fi
[ ! -e /out/file ]
echo result > /out/file
busybox grep -qx result /out/file
echo private-stdout
echo private-stderr >&2
SH
clean() {
    [ ! -e "$work/escaped" ]
    [ ! -e "$base/out/file" ]
    [ "$(cat "$base/input/file")" = source ]
    [ -z "$(find "$work" -name .branch)" ]
    [ -z "$(find /sys/fs/cgroup -type d -name 'conc-*')" ]
    if grep -Fq "$work/" /proc/self/mountinfo; then exit 1; fi
    for audit in "$reports"/*/0001/audit.json; do
        [ -s "$audit" ] || continue
        pid=$(sed -n 's/.*"host_pid":\([0-9]*\).*/\1/p' "$audit")
        [ -z "$pid" ] || [ ! -e "/proc/$pid" ]
    done
}
pass() {
    "$terra" run "$@" > "$work/result" 2>> "$work/err"
    grep -q '"complete":true' "$work/result"
    grep -q '"status":"PASS"' "$work/result"
    if grep -Eq "$work|/sys/fs/cgroup|private-|host_pid" "$work/result"; then exit 1; fi
    clean
}
fail() {
    if "$terra" "$@" >> "$work/rejected" 2>> "$work/err"; then exit 1; fi
    clean
}
# A missing option argument must not swallow a required isolation option.
for opt in --plugin --report --skip --profile; do
    code=0
    "$terra" run "$opt" --with-srt -- demo echo forbidden-launch > "$work/invalid" 2>> "$work/err" || code=$?
    [ "$code" = 2 ] && [ ! -s "$work/invalid" ] || exit 1
    [ -z "$(ls -A "$reports")" ]
done
pass -- demo sh /bin/test
set -- "$reports"/*
[ "$#" = 1 ]
report=$1
[ "$(ls -A "$reports" | wc -l)" -eq 1 ]
grep -q '"verified":true' "$report/0001/audit.json"
grep -q '"samples":\[' "$report/0001/samples.json"
grep -qx private-stdout "$report/0001/stdout"
grep -qx private-stderr "$report/0001/stderr"
"$terra" inspect "$report" > "$work/inspect" 2>> "$work/err"
"$terra" export "$report" --format jsonl > "$work/export" 2>> "$work/err"
"$terra" check "$report" > "$work/check" 2>> "$work/err"
pass --report "$reports/repeat" -- demo sh /bin/test
grep -qx private-stdout "$reports/repeat/0001/stdout"
fail run --report "$reports/nonzero" -- demo sh -c 'echo started; exit 7'
grep -qx started "$reports/nonzero/0001/stdout"
fail run --report "$reports/checker" --plugin /missing -- demo true
grep -q '"check":"plugin","status":"ERROR"' "$work/rejected"
# Skipping a verdict cannot convert a failed target into a successful run.
fail run --report "$reports/skip" --skip expectations -- demo false
fail run --report "$reports/repeat" -- demo echo forbidden-launch
grep -qx private-stdout "$reports/repeat/0001/stdout"
mv "$base/bin/busybox" "$base/bin/absent"
fail run --report "$reports/startup" -- demo true
mv "$base/bin/absent" "$base/bin/busybox"

interrupt=$reports/interrupt
"$terra" run --report "$interrupt" -- demo sh -c 'echo ready; exec busybox sleep 30' > "$work/interrupted" 2>> "$work/err" &
runner=$!
for i in $(seq 1 150); do
    [ ! -s "$interrupt/0001/stdout" ] || break
    sleep 0.01
done
grep -qx ready "$interrupt/0001/stdout"
kill -TERM "$runner"
if wait "$runner"; then exit 1; fi
clean

# Cancellation during digest verification must not leave a passing command.
late=$reports/late
dd if=/dev/zero of="$base/input/block" bs=65536 count=64 2>/dev/null
"$terra" run --report "$late" -- demo dd if=/input/block bs=65536 count=64 > "$work/late" 2>> "$work/err" &
runner=$!
while [ ! -f "$late/summary.json" ]; do kill -0 "$runner"; sleep 0.01; done
kill -TERM "$runner"
if wait "$runner"; then exit 1; fi
grep -q '"interrupted":true' "$work/late"
rm "$base/input/block"
clean

# Prevent discard of a live trial by placing a foreign entry in the private
# workspace. Do not delete it on behalf of the runner. Verify a safe locator
# and the failed cleanup receipt before explicitly recovering this fixture.
retained=$reports/retained
"$terra" run --report "$retained" -- demo sh -c 'echo ready; busybox sleep 1' > "$work/failed-cleanup" 2>> "$work/err" &
runner=$!
for i in $(seq 1 150); do
    [ ! -s "$retained/0001/stdout" ] || break
    sleep 0.01
done
grep -qx ready "$retained/0001/stdout"
branch=$retained/0001/.branch
echo preserve > "$branch/foreign"
if wait "$runner"; then exit 1; fi
grep -qx preserve "$branch/foreign"
grep -q '"recovery_required":{"resource":"branch","trial_id":"0001"}' "$work/failed-cleanup"
code=0
"$terra" inspect "$retained" > "$work/inspect-failure" || code=$?
[ "$code" = 1 ]
grep -q '"missing":"cleanup_failed"' "$work/inspect-failure"
rm "$branch/foreign"
"$terra" branch discard "$branch"
clean
echo 'managed: failed recovery retained foreign entry, reported trial and recovered explicitly: OK'

# Both an absolute guest command and a PATH-resolvable alias would leave a marker.
printf '#!/bin/sh\necho escaped > %s/escaped\n' "$work" > "$work/demo"
chmod 700 "$work/demo"
export PATH=$work:$PATH
reject() {
    fail run -- "$1" sh -c "echo forbidden-launch; echo escaped > '$work/escaped'; exit 0"
    for out in "$reports"/*/0001/stdout; do
        if grep -qx forbidden-launch "$out"; then exit 1; fi
    done
}
reject /bin/busybox
chmod 666 "$TERA_MANAGED"
reject demo
rm "$TERA_MANAGED"
reject demo
settings '"external":false' ''
reject demo
settings "$off" ''
pass --report "$reports/offline" -- demo sh -ec 'if busybox wget -qO - http://127.0.0.1:9000/; then exit 1; fi'
settings "$off" ',"service":{"port":9000}'
reject demo
settings "$local_only" ''
reject demo
settings "$local_only" ',"service":{"port":9000}'
pass --report "$reports/local" -- demo sh -ec '[ "$(busybox wget -qO - http://127.0.0.1:9000/)" = ok ]'
# Same workload in the four topologies. The only non-loopback route is
# a point-to-point link to a disposable worker in a second network namespace.
for external in true false; do
    for loopback in false true; do
        extra=''
        if [ "$loopback" = true ]; then extra=',"service":{"port":9000}'; fi
        settings "\"external\":$external,\"loopback\":$loopback" "$extra"
        dest=$reports/net-$external-$loopback
        pass --report "$dest" -- demo sh -ec '
            get() { busybox wget -T 2 -qO - "http://$1/" || echo denied; }
            echo "$(get 192.0.2.2:9001) $(get 127.0.0.1:9000) $(get 192.0.2.2:9002)"
        '
        peer=denied; local=denied
        if [ "$external" = true ]; then peer=peer; fi
        if [ "$loopback" = true ]; then local=ok; fi
        grep -qx "$peer $local denied" "$dest/0001/stdout"
        grep -q '"verified":true' "$dest/0001/audit.json"
        if [ "$external" = true ]; then grep -q 'access.peer' "$dest/0001/audit.json"; fi
        echo "managed: external=$external loopback=$loopback: $peer $local; ungranted port denied"
    done
done
# Even with the same allowed port, neither fixture substitutes for the other.
settings '"external":true,"loopback":true' ',"service":{"port":9001}'
pass --report "$reports/same-port" -- demo sh -ec '
    [ "$(busybox wget -qO - http://192.0.2.2:9001/)" = peer ]
    [ "$(busybox wget -qO - http://127.0.0.1:9001/)" = ok ]'
# No spare PID for the peer. Do not silently run with fewer constraints.
settings '"external":true,"loopback":false' ''
sed -i 's/"pids":32/"pids":1/' "$TERA_MANAGED"
fail run --report "$reports/no-peer" -- demo echo forbidden-launch
[ ! -s "$reports/no-peer/0001/stdout" ]
grep -q '"matched":false' "$reports/no-peer/0001/result.json"
settings "$off" ''
sed -i 's/"access":{/"access":{"synthetic_peer":true,/' "$TERA_MANAGED"
reject demo
echo 'managed: verified runs, reports, failure cleanup and network policy: OK'
