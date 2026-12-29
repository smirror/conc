#!/bin/sh
set -eu
conc=$1
cg=/sys/fs/cgroup
parent=$cg/conc-test-$$
work=$(mktemp -d)
root=$work/root
mkdir "$root"
runner=
cleanup() {
    if [ -n "$runner" ]; then touch "$root/stop"; wait "$runner" || :; fi
    rmdir "$parent" || :
    rm -rf "$work"
}
trap cleanup EXIT
mkdir "$root/proc"
cp "$2" "$root/busybox"
config=$root/test.json
echo "{\"limits\":{\"parent\":\"$parent\",\"cpu_quota_us\":50000,\"memory_bytes\":536870912,\"pids\":8}}" > "$config"
"$conc" plan "$root" --config "$config" -- /busybox true | grep 'memory.max'
"$conc" explain "$root" --config "$config" -- /busybox true | grep 'pivot_root'
[ ! -e "$parent" ]
# A plan is portable. Only this VM fixture delegates controllers to the runtime.
echo '+cpu +memory +pids' > "$cg/cgroup.subtree_control"
mkdir "$parent"
echo 268435456 > "$parent/memory.max"
echo '+cpu +memory +pids' > "$parent/cgroup.subtree_control"
"$conc" run "$root" --config "$config" -- /busybox sh -c ': > /ready; while [ ! -e /stop ]; do /busybox sleep 0.1; done' &
runner=$!
i=0
while [ ! -f "$root/ready" ]; do i=$((i+1)); [ "$i" -lt 50 ] || exit 1; sleep 0.05; done
child=$(cat "/proc/$runner/task/$runner/children" | awk '{print $1}')
grep -qx "$child" "$parent/conc-$runner/cgroup.procs"
[ "$(cat "$parent/conc-$runner/memory.max")" = 536870912 ]
verify() {
    code=0
    "$conc" verify "$root" --config "$config" --pid "$@" > "$root/report" || code=$?
    [ "$code" = 1 ]
}
verify "$child"
grep -F "memory.max: different requested=536870912 observed=268435456 source=$parent/memory.max" "$root/report"
grep 'cpu.max: match' "$root/report"
grep 'pids.max: match' "$root/report"
grep -F "cgroup.parent: match requested=$parent observed=$parent" "$root/report"
[ "$(grep -c ': match' "$root/report")" = 9 ]
verify "$child" --json
grep -q '"observed":"268435456".*"status":"different"' "$root/report"
echo max > "$parent/memory.max"
"$conc" verify "$root" --pid "$child" --config "$config" --json > "$root/report"
grep -q '"observed":"536870912"' "$root/report"
# A half-microsecond difference is not an exact match, even if the
# integer part of the scaled quota is the requested 50000.
echo '100001 200000' > "$parent/conc-$runner/cpu.max"
verify "$child"
grep -F 'cpu.max: different requested=50000 observed=10000100000/200000' "$root/report"
touch "$root/stop"
wait "$runner"
[ ! -d "$parent/conc-$runner" ]
runner=
verify "$child" --json
grep -q '"observed":null.*"status":"unknown"' "$root/report"
verify "$child"
grep 'memory.max: unknown' "$root/report"
# Present just the delegated subtree as the cgroup mount in a disposable
# mount namespace. Its own cap must not disappear from the sample.
echo 268435456 > "$parent/memory.max"
echo '{"limits":{"memory_bytes":536870912}}' > "$config"
unshare -m sh -ec '
    mount --make-rprivate /
    mount --bind "$1" /sys/fs/cgroup
    "$2" run "$3" --config "$4" --samples "$5" -- /busybox sleep 0.15
' sh "$parent" "$conc" "$root" "$config" "$work/ceilings"
grep -Fq '"ancestor":true,"effective":"268435456"' "$work/ceilings"
echo 'cgroup v2 limits, delegated mount root, ancestor, plan and unobservable child: OK'
