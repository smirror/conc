#!/bin/sh
# Test unequal claims against the very same live workload, not a new run.
set -eu
conc=$1
work=$(mktemp -d)
root=$work/root
runner=
cleanup() {
    if [ -n "$runner" ]; then touch "$root/out/stop"; wait "$runner" || :; fi
    rm -rf "$work"
}
trap cleanup EXIT
mkdir -p "$root/proc" "$root/scratch" "$root/bin" "$root/out" "$root/input"
cp "$2" "$root/bin/busybox"
cat > "$work/config" <<'JSON'
{"access":{"read":["/input"],"write":["/out"],"execute":["/bin"]},"service":{"port":8080},"scratch_bytes":65536,"timeout_ms":10000}
JSON
"$conc" run "$root" --config "$work/config" --audit "$work/audit" -- /bin/busybox sh -ec '
    : > /out/ready
    while [ ! -e /out/stop ]; do busybox sleep 0.1; done
' &
runner=$!
i=0
while [ ! -f "$root/out/ready" ]; do
    kill -0 "$runner"
    i=$((i+1)); [ "$i" -lt 80 ]; sleep 0.05
done
child=$(awk '{print $1}' "/proc/$runner/task/$runner/children")
grep -Fq '"verified":true' "$work/audit"
for name in access.read access.write access.execute access.tcp scratch_bytes tcp.listener timeout_ms; do
    grep -Fq "\"property\":\"$name\"" "$work/audit"
done
# A procfs-only inspector cannot reconstruct Landlock rules. It must never
# report them as a match, even when the requested profile really is correct.
verify() {
    code=0
    "$conc" verify "$root" --pid "$child" --config "$1" > "$work/report" || code=$?
    [ "$code" = 1 ]
}
verify "$work/config"
grep 'scratch_bytes: match requested=65536 observed=65536' "$work/report"
grep 'tcp.listener: match requested=127.0.0.1:8080' "$work/report"
grep 'access.tcp: unknown' "$work/report"
echo '{"scratch_bytes":131072}' > "$work/wrong"
verify "$work/wrong"
grep 'scratch_bytes: different requested=131072 observed=65536' "$work/report"
echo '{"access":{"write":["/input"],"execute":["/bin"]}}' > "$work/wrong"
verify "$work/wrong"
grep -F 'access.write: unknown requested=["/input"]' "$work/report"
echo '{"access":{},"service":{"port":8081}}' > "$work/wrong"
verify "$work/wrong"
grep 'tcp.listener: different requested=127.0.0.1:8081 observed=127.0.0.1:8080' "$work/report"
grep -F 'access.tcp: unknown requested=127.0.0.1:8081' "$work/report"
touch "$root/out/stop"
wait "$runner"
runner=
# A request that includes unobservable behavior cannot authorize exec.
echo '{"service":{"port":8080,"delay_ms":10}}' > "$work/unsupported"
code=0
"$conc" run "$root" --config "$work/unsupported" --audit "$work/rejected" -- /bin/busybox touch /out/bad 2> "$work/stderr" || code=$?
[ "$code" = 125 ] && [ ! -e "$root/out/bad" ] || exit 1
grep -Fq '"verified":false' "$work/rejected"
echo 'pre-exec receipt, negative access/TCP/scratch checks, fail-closed before exec: OK'

# Freeze only the disposable fixture subtree. The exact same configuration
# must run normally with time left, not after the audit budget has elapsed.
cg=/sys/fs/cgroup
echo +pids > "$cg/cgroup.subtree_control"
parent=$cg/deadline-$$
mkdir "$parent"
echo +pids > "$parent/cgroup.subtree_control"
for case in normal stalled queued; do
    echo "{\"limits\":{\"parent\":\"$parent\",\"pids\":8},\"timeout_ms\":400,\"access\":{\"execute\":[\"/bin\"],\"write\":[\"/out\"]}}" > "$work/budget"
    if [ "$case" != normal ]; then echo 1 > "$parent/cgroup.freeze"; fi
    "$conc" run "$root" --config "$work/budget" --audit "$work/audit-$case" -- /bin/busybox touch "/out/$case" 2> "$work/budget-stderr" &
    runner=$!
    group=$parent/conc-$runner
    if [ "$case" != normal ]; then
        i=0
        until [ -e "$group/cgroup.procs" ] && read -r pid < "$group/cgroup.procs"; do
            i=$((i+1)); [ "$i" -lt 100 ]; sleep 0.002
        done
        if [ "$case" = queued ]; then
            # The valid child can finish the probe but cannot cross the gate
            # while the supervisor is descheduled. Resume only after expiry.
            kill -STOP "$runner"
            echo 0 > "$parent/cgroup.freeze"
            sleep 0.60
            kill -CONT "$runner"
        fi
    fi
    code=0
    wait "$runner" || code=$?
    runner=
    echo 0 > "$parent/cgroup.freeze"
    [ ! -e "$group" ]
    if [ "$case" = normal ]; then
        [ "$code" = 0 ] && [ -e "$root/out/$case" ] || { cat "$work/budget-stderr"; exit 1; }
        grep -q '"verified":true' "$work/audit-$case"
        echo 'deadline 400ms normal: audited exec succeeded; cgroup removed'
    else
        [ "$code" = 124 ] && [ ! -e "$root/out/$case" ] && [ ! -d "/proc/$pid" ] || { cat "$work/budget-stderr"; exit 1; }
        grep -q "deadline exceeded during audit; reaped child $pid" "$work/budget-stderr"
        echo "deadline 400ms $case: exit=124; no app marker; child $pid reaped; cgroup removed"
    fi
done
rmdir "$parent"
