#!/bin/sh
# Disposable offline guest with the M6 rootfs staged on the ISO.
set -eu
conc=${1:-/terra}
bb=${2:-/bin/busybox}
cg=/sys/fs/cgroup
tmp=$(mktemp -d /tmp/conc-trials.XXXXXX)
base=$tmp/base
out=$tmp/reports
runner=
restore=
cleanup() {
    if [ -n "$runner" ]; then wait "$runner" || :; fi
    if [ -n "$restore" ]; then echo "$restore" > "$cg/cgroup.subtree_control"; fi
    if grep -Fq " $tmp/" /proc/self/mountinfo; then
        echo "inspect mounted workspace: $tmp" >&2
        exit 1
    fi
    rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

clean() {
    if grep -Fq " $tmp/" /proc/self/mountinfo; then exit 1; fi
    for group in "$cg"/conc-*; do [ ! -d "$group" ]; done
    [ ! -e "$out/.work" ]
    [ ! -e "$out/.audit.json" ]
    cmp /replay/data/value "$base/data/value"
    [ "$(stat -c %u:%a "$base/data")" = 65534:555 ]
    [ "$(ls -A "$base/data")" = value ]
}

cp -a /replay "$base"
chmod u+w "$base/bin"
cp "$bb" "$base/bin/busybox"
chown 65534 "$base/data"
chmod 555 "$base/data"
for controller in cpu memory pids; do
    if ! grep -qw "$controller" "$cg/cgroup.subtree_control"; then restore="$restore -$controller"; fi
done
echo '+cpu +memory +pids' > "$cg/cgroup.subtree_control"
"$conc" trials --help > "$tmp/help"
grep -Fq 'terra trials BASE REPORT_DIR' "$tmp/help"
"$conc" trials "$base" "$out" > "$tmp/log" 2>&1 || { cat "$tmp/log"; exit 1; }
clean
grep -Fq 'deadline exceeded' "$tmp/log"
grep -Fq '"replay_match":true' "$tmp/log"
for name in success failure timeout; do
    report=$out/$name.json
    grep -Fq '"verified":true' "$report"
    grep -Fq '"service":null' "$report"
    for key in cpu.max memory.max pids.max net NoNewPrivs Seccomp CapBnd CapEff CapPrm CapInh CapAmb access.read access.write access.execute access.tcp timeout_ms; do
        grep -Fq "\"property\":\"$key\"" "$report"
    done
    grep -Fq '"observed":"denied","property":"access.tcp"' "$report"
    grep -Fq 'Landlock grants + restricted child probes' "$report"
    pids=$(grep -o '"host_pid":[0-9]*' "$report" | cut -d: -f2)
    [ -n "$pids" ]
    for pid in $pids; do [ ! -d "/proc/$pid" ]; done
done
ok=$out/success.json
fail=$out/failure.json
slow=$out/timeout.json
grep -Fq '"outcome":"success"' "$ok"
grep -Fq '"code":0' "$ok"
grep -Fq '"diff":{"data/attempt":"added","data/value":"modified"}' "$ok"
grep -Fq '"trace":"success.trace.json"' "$ok"
grep -Fq '"review":"review/data/value"' "$ok"
grep -Fq '"write":["/data"]' "$ok"
grep -Fq '"outcome":"test_failed"' "$fail"
grep -Fq '"code":28' "$fail"
grep -Fq '"diff":{"data/attempt":"added"}' "$fail"
grep -Fq '"trace":"failure.trace.json"' "$fail"
grep -Fq '"matched":true' "$fail"
grep -Fq '"result":-28,"injected":true' "$out/failure.trace.json"
[ "$(sed 's/,"target":.*//' "$out/failure.trace.json")" = "$(sed 's/,"target":.*//' "$out/success.trace.json")" ]
grep -Fq '"outcome":"timeout"' "$slow"
grep -Fq '"code":124' "$slow"
grep -Fq '"timeout_ms":1000' "$slow"
grep -Fq '"diff":{}' "$slow"
grep -Fq '"trace":null' "$slow"
[ "$(find "$out" -type d | wc -l)" -eq 3 ]
[ "$(find "$out/review" ! -type d)" = "$out/review/data/value" ]
[ ! -L "$out/review/data/value" ]
printf 'saved 1700000000 sample=2a\n' > "$tmp/expected"
cmp "$tmp/expected" "$out/review/data/value"
digest=$(sha256sum "$out/review/data/value")
grep -Fq "\"/data/value\":\"${digest%% *}\"" "$out/success.trace.json"

# Reject output collisions without touching existing data. An exec error on
# the sleep branch must not be counted as a timeout or leave partial reports.
if "$conc" trials "$base" "$out"; then exit 1; fi
cmp "$tmp/expected" "$out/review/data/value"
if "$conc" trials "$base" "$base/reports"; then exit 1; fi
[ ! -e "$base/reports" ]
chmod -x "$base/bin/busybox"
if "$conc" trials "$base" "$tmp/error" > "$tmp/error.log" 2>&1; then exit 1; fi
grep -Fq 'executable access: Permission denied' "$tmp/error.log" || { cat "$tmp/error.log"; exit 1; }
grep -Fq '"verified":false' "$tmp/error.log"
[ ! -e "$tmp/error" ]
clean
chmod +x "$base/bin/busybox"
# Executable permission is not a promise that the binary format is valid.
# Exercise the actual execve failure path independently of the DAC probe.
mv "$base/bin/busybox" "$tmp/busybox"
echo invalid > "$base/bin/busybox"
chmod +x "$base/bin/busybox"
if "$conc" trials "$base" "$tmp/bad-format" > "$tmp/format.log" 2>&1; then exit 1; fi
grep -Fq 'exec /bin/busybox: Exec format error' "$tmp/format.log" || { cat "$tmp/format.log"; exit 1; }
[ ! -e "$tmp/bad-format" ]
clean
mv "$tmp/busybox" "$base/bin/busybox"
echo 'trials: mode denial before exec and exec format failure both rejected and cleaned'

# Interrupt only the outer driver, after observing the actual sleeping task.
"$conc" trials "$base" "$tmp/interrupted" > "$tmp/interrupt.log" 2>&1 &
runner=$!
i=0
while :; do
    for group in "$cg"/conc-*; do
        [ -d "$group" ] || continue
        read -r pid < "$group/cgroup.procs" || continue
        if tr '\000' ' ' < "/proc/$pid/cmdline" | grep -q 'busybox sleep 30'; then break 2; fi
    done
    i=$((i + 1))
    [ "$i" -lt 200 ] || { cat "$tmp/interrupt.log"; exit 1; }
    sleep 0.02
done
[ "$(cat "$group/cpu.max")" = '50000 100000' ]
[ "$(cat "$group/memory.max")" = 67108864 ]
[ "$(cat "$group/pids.max")" = 8 ]
net=$(readlink "/proc/$pid/ns/net")
[ "$net" != "$(readlink /proc/self/ns/net)" ]
grep -q '^NoNewPrivs:.*1$' "/proc/$pid/status"
grep -q '^Seccomp:.*2$' "/proc/$pid/status"
for field in CapEff CapPrm CapInh CapBnd CapAmb; do
    grep -q "^$field:.*0000000000000000$" "/proc/$pid/status"
done
kill -TERM "$runner"
if wait "$runner"; then exit 1; fi
runner=
grep -Fq 'trials interrupted' "$tmp/interrupt.log"
[ ! -d "/proc/$pid" ]
[ ! -e "$tmp/interrupted" ]
clean
echo 'trials: verified save, replayed failure, timeout, review and cleanup: OK'
