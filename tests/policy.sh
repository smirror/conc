#!/bin/sh
# Probe the same grants with different DAC modes, then vary only the claimed
# behavior of an already running service. Check reports AND workload effects.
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
mkdir -p "$root/bin" "$root/out" "$root/proc"
cp "$2" "$root/bin/busybox"
config=$work/config
policy='"access":{"execute":["/bin"],"write":["/out"]}'
echo "{$policy}" > "$config"

# Run as uid 0. With CAP_DAC_OVERRIDE still effective both 0555 directories
# would be writable; test the actual post-exec app as an independent control.
for mode in 0700 0555 0755; do
    chmod "$mode" "$root/out"
    audit=$work/audit-$mode
    result=0
    "$conc" run "$root" --config "$config" --audit "$audit" -- /bin/busybox sh -ec \
        'echo executed; echo saved > /out/audited' > "$work/output" 2> "$work/errors" || result=$?
    actual=0
    "$conc" run "$root" --config "$config" -- /bin/busybox sh -ec \
        'echo saved > /out/direct' 2> "$work/direct-errors" || actual=$?
    for set in CapEff CapPrm CapInh CapBnd CapAmb; do
        grep -Fq "\"observed\":\"0000000000000000\",\"property\":\"$set\"" "$audit"
    done
    if [ "$mode" = 0555 ]; then
        [ "$actual" -ne 0 ] && [ "$result" = 125 ] || exit 1
        grep -Fq 'Permission denied' "$work/direct-errors"
        grep -Fq '"verified":false' "$audit"
        grep -Fq '"property":"access.write"' "$audit"
        grep -Fq 'Permission denied' "$audit"
        [ ! -s "$work/output" ] && [ ! -e "$root/out/audited" ] && [ ! -e "$root/out/direct" ] || exit 1
        echo "DAC $mode CapEff=0: direct write denied, verified=false, exec blocked (125)"
    else
        [ "$actual" = 0 ] && [ "$result" = 0 ] || exit 1
        grep -Fq '"verified":true' "$audit"
        cmp "$root/out/direct" "$root/out/audited"
        rm "$root/out/direct" "$root/out/audited"
        echo "DAC $mode CapEff=0: verified=true, both writes succeeded"
    fi
done

# Directory enumeration, lookup and opening the actual file are separate
# checks. Hold the grant and program fixed, change only the input's DAC.
mkdir -p "$root/input/nested"
printf 'fixture\n' > "$root/input/nested/file"
echo '{"access":{"execute":["/bin"],"read":["/input"]}}' > "$work/read-config"
for row in '0555 0555 0444 allow' '0444 0555 0444 reject' '0555 0444 0444 reject' '0555 0555 0000 reject'; do
    set -- $row
    chmod "$1" "$root/input"
    chmod "$2" "$root/input/nested"
    chmod "$3" "$root/input/nested/file"
    audit=$work/read-$1-$2-$3
    direct=0; audited=0
    "$conc" run "$root" --config "$work/read-config" -- /bin/busybox cat /input/nested/file > "$work/read" 2> "$work/denial" || direct=$?
    "$conc" run "$root" --config "$work/read-config" --audit "$audit" -- /bin/busybox sh -ec \
        'echo started; busybox cat /input/nested/file' > "$work/observed" 2> "$work/error" || audited=$?
    if [ "$4" = allow ]; then
        [ "$direct" = 0 ] && [ "$audited" = 0 ] || exit 1
        grep -Fq '"verified":true' "$audit"
        grep -qx fixture "$work/read"
        printf 'started\nfixture\n' > "$work/want"
        cmp "$work/want" "$work/observed"
        echo "read DAC $1/$2/$3: direct read OK, verified=true, audited read OK"
    else
        [ "$direct" != 0 ] && [ "$audited" = 125 ] && [ ! -s "$work/observed" ] || exit 1
        grep -Fq 'Permission denied' "$work/denial"
        grep -Fq '"verified":false' "$audit"
        grep -Fq '"observed":null,"property":"access.read"' "$audit"
        grep -Eq 'input (directory read/search|file open): Permission denied' "$audit"
        echo "read DAC $1/$2/$3: direct read denied, verified=false, exec blocked (125), no marker"
    fi
done

for actual in false true; do
    case $actual in false) response='HTTP 200';; true) response=disconnect;; esac
    audit=$work/http-$actual
    echo "{$policy,\"service\":{\"port\":8080,\"disconnect\":$actual}}" > "$config"
    "$conc" run "$root" --config "$config" --audit "$audit" -- /bin/busybox sh -ec '
        : > /out/ready
        while [ ! -e /out/stop ]; do busybox sleep 0.05; done
    ' &
    runner=$!
    i=0
    while [ ! -f "$root/out/ready" ]; do
        kill -0 "$runner"
        i=$((i+1)); [ "$i" -lt 80 ]; sleep 0.05
    done
    grep -Fq '"verified":true' "$audit"
    grep -Fq "\"observed\":\"$response\",\"property\":\"service.behavior\"" "$audit"
    child=$(awk '{print $1}' "/proc/$runner/task/$runner/children")
    for claim in '' ',"disconnect":true' ',"delay_ms":10' ',"dns":true'; do
        echo "{\"service\":{\"port\":8080$claim}}" > "$work/claim"
        code=0
        "$conc" verify "$root" --pid "$child" --config "$work/claim" > "$work/report" || code=$?
        [ "$code" = 1 ]
        grep -q '^tcp.listener: match ' "$work/report"
        grep -q '^service.behavior: unknown ' "$work/report"
        unknown=1
        if [ "$claim" = ',"delay_ms":10' ]; then
            grep -q '^service.delay_ms: unknown ' "$work/report"
            unknown=2
        fi
        [ "$(grep -vc ': match ' "$work/report")" = "$unknown" ]
        echo "PID $child port 8080 observed=$response claim=${claim:-default} listener=match behavior=unknown exit=$code"
    done
    touch "$root/out/stop"
    wait "$runner"
    runner=
    rm "$root/out/ready" "$root/out/stop"
done
echo 'policy matrix: matching, conflicting and unobservable cases: OK'
