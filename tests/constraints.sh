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
