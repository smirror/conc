#!/bin/sh
# Only inside the disposable Linux VM. Change ancestor limits, not the suite.
set -eu
terra=$1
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
run() { "$terra" scenario "$@"; }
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
# Exercise both outcomes, including a sleep longer than the old client timeout.
# Only the raw receipt carries elapsed times; repeated reports must compare equal.
for disconnect in true false; do
    case $disconnect in
        true) delay=25; response=disconnect;;
        false) delay=1100; response='HTTP 200';;
    esac
    sed "s/\"config\":{/\"config\":{\"service\":{\"port\":9000,\"delay_ms\":$delay,\"disconnect\":$disconnect},/;s/2000/4000/" "$work/suite" > "$work/delayed"
    run check "$work/delayed"
    for id in a b; do
        report=$work/delay-$disconnect-$id
        expect 0 test "$base" "$work/delayed" "$report"
        clean "$report"
        grep -qx started "$report/0001/stdout"
        audit=$report/0001/audit.json
        grep -Fq "\"observed\":\"$response\",\"property\":\"service.behavior\"" "$audit"
        grep -Fq "\"observed\":\"$delay\",\"property\":\"service.delay_ms\"" "$audit"
        grep -Fq "\"sleep_ms\":$delay" "$audit"
        for clock in worker_us client_us; do
            elapsed=$(sed -n "s/.*\"$clock\":\([0-9]*\).*/\1/p" "$audit")
            [ "$elapsed" -ge "$((delay * 1000))" ]
        done
    done
    run compare "$work/delay-$disconnect-a" "$work/delay-$disconnect-b" | grep -q '"equal":true'
done
# A rewritten digest alone cannot promote a short measurement to a match.
for key in worker_us client_us sleep_ms; do
    copy=$work/bad-$key
    cp -a "$report" "$copy"
    raw=$copy/0001/audit.json
    old=$(sha256sum "$raw" | cut -d' ' -f1)
    sed -i "s/\"$key\":[0-9]*/\"$key\":1/" "$raw"
    new=$(sha256sum "$raw" | cut -d' ' -f1)
    [ "$old" != "$new" ]
    sed -i "s/$old/$new/" "$copy/summary.json"
    expect 2 compare "$copy" "$copy"
    grep -q 'inconsistent HTTP delay evidence' "$work/err"
done
# Changing both copies of the case cannot relabel a receipt with a different delay.
for file in case.json config.json; do
    sed -i 's/"delay_ms":1100/"delay_ms":10/' "$report/0001/$file"
done
expect 2 compare "$report" "$report"
grep -q 'inconsistent audit request' "$work/err"
# A deadline before the first byte is not a successful disconnect or app timeout.
sed 's/4000/400/;s/"exit":0/"exit":124/' "$work/delayed" > "$work/short"
expect 125 test "$base" "$work/short" "$work/expired"
[ ! -s "$work/expired/0001/stdout" ] && [ ! -e "$work/expired/summary.json" ] || exit 1
grep -q 'deadline exceeded during audit' "$work/expired/0001/stderr"
echo 'HTTP delay: worker and client minimum, disconnect, repeat equality, changed request and deadline: OK'
# A successful receipt also requires EPERM for UDP under the workload filter.
sed 's/"config":{/"config":{"service":{"port":9000,"dns":true,"dns_expect":"127.0.0.1","disconnect":true,"delay_ms":25},/' "$work/suite" > "$work/dns"
expect 0 test "$base" "$work/dns" "$work/dns-ok"
clean "$work/dns-ok"
grep -qx started "$work/dns-ok/0001/stdout"
code=0
"$terra" run "$base" --config "$work/dns-ok/0001/config.json" -- /bin/busybox echo started > "$work/no-audit" 2> "$work/err" || code=$?
[ "$code" = 2 ] && [ ! -s "$work/no-audit" ] || exit 1
grep -Fq 'dns_expect requires audit' "$work/err"
result=$work/dns-ok/0001/result.json
grep -Fq '"service.dns":{"observed":"127.0.0.1","requested":"127.0.0.1","status":"match"}' "$result"
grep -Fq '"service.behavior":{"observed":"disconnect"' "$result"
grep -Fq '"service.delay_ms":{"observed":"25"' "$result"
sed 's/127\.0\.0\.1/192.0.2.1/' "$work/dns" > "$work/wrong-answer"
expect 1 test "$base" "$work/wrong-answer" "$work/dns-different"
clean "$work/dns-different"
[ ! -s "$work/dns-different/0001/stdout" ]
"$terra" export "$work/dns-different" --format jsonl > "$work/denied.jsonl"
grep -q '"stage":"enforce".*"outcome":"blocked"' "$work/denied.jsonl"
grep -q '"stage":"execute".*"outcome":"not_run"' "$work/denied.jsonl"
grep -q '"stage":"check".*"outcome":"not_run"' "$work/denied.jsonl"
(
rc=0; "$terra" check --scope "$work/dns-different" > "$work/scoped-block" || rc=$?
[ "$rc" -eq 1 ]
grep -qF '"status":"FAIL"' "$work/scoped-block"
rc=0; "$terra" scenario compare --scope "$work/dns-different" "$work/missing-peer" > "$work/scoped-pair" || rc=$?
[ "$rc" -eq 1 ]
grep -qF '"known_failure_before":true' "$work/scoped-pair"
grep -qF '"status":"FAIL"' "$work/scoped-pair"
grep -qF '"regression":false' "$work/scoped-pair"
echo 'audit: enforcement failure preserved'
)
# A denied command cannot also have a successful exec receipt.
cp -a "$work/dns-different" "$work/contradiction"
cp "$work/dns-ok/0001/execution.json" "$work/contradiction/0001/execution.json"
for action in inspect export; do
    set -- "$action" "$work/contradiction"
    if [ "$action" = export ]; then set -- "$@" --format jsonl; fi
    code=0; "$terra" "$@" > "$work/contradiction.out" 2> "$work/diagnostic" || code=$?
    [ "$code" = 2 ] && [ ! -s "$work/contradiction.out" ] && [ -s "$work/diagnostic" ] || exit 1
done
grep -Fq '"exit":125' "$work/dns-different/0001/result.json"
grep -Fq '"service.dns":{"observed":"127.0.0.1","requested":"192.0.2.1","status":"different"}' "$work/dns-different/0001/result.json"
run compare "$work/dns-ok" "$work/dns-ok" | grep -q '"equal":true'
for file in case.json config.json; do
    sed -i 's/"dns_expect":"127\.0\.0\.1"/"dns_expect":"192.0.2.1"/' "$work/dns-ok/0001/$file"
done
expect 2 compare "$work/dns-ok" "$work/dns-ok"
grep -q 'inconsistent audit request' "$work/err"
chmod 000 "$base/input/file"
expect 1 test "$base" "$work/dns" "$work/dns-unknown"
clean "$work/dns-unknown"
[ ! -s "$work/dns-unknown/0001/stdout" ]
"$terra" export "$work/dns-unknown" --format jsonl > "$work/unknown.jsonl"
grep -q '"stage":"enforce".*"outcome":"unknown".*"missing":"insufficient_evidence"' "$work/unknown.jsonl"
grep -q '"stage":"execute".*"outcome":"not_run"' "$work/unknown.jsonl"
grep -Fq '"observed":null,"property":"service.dns"' "$work/dns-unknown/0001/audit.json"
expect 2 compare --regressions-only "$work/dns-unknown" "$work/dns-unknown"
echo 'DNS fixture: match, mismatch, unknown, HTTP disconnect + delay and restricted UDP denial: OK'
# An earlier failed probe leaves the delayed response unknown, not verified.
expect 1 test "$base" "$work/delayed" "$work/unmeasured"
clean "$work/unmeasured"
[ ! -s "$work/unmeasured/0001/stdout" ]
grep -Fq '"observed":null,"property":"service.behavior"' "$work/unmeasured/0001/audit.json"
expect 2 compare --regressions-only "$work/unmeasured" "$work/unmeasured"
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
for rule in 's/"audit":true/"audit":null/' 's/"access":{.*}}/"service":{"port":9000,"delay_ms":5}}/'; do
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
"$terra" scenario test "$base" "$work/slow" "$work/interrupt" > "$work/log" 2>&1 &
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
