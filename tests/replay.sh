#!/bin/sh
# Run in the disposable guest with /replay staged by replay-assets.py.
set -eu
conc=${1:-/terra}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
root=$tmp/root
log=$tmp/report
trace=$tmp/failure.json
scenario=$tmp/scenario.json
export CONC_HOST_ONLY=do-not-record-this

fresh() {
    rm -rf "$root"
    cp -a /replay "$root"
    chmod u+w "$root" "$root/data"
}
expect() {
    want=$1
    shift
    got=0
    "$conc" "$@" >"$log" 2>&1 || got=$?
    if [ "$got" != "$want" ]; then
        cat "$log" >&2
        echo "expected $want, got $got: $*" >&2
        exit 1
    fi
    [ ! -e "$root/data/.conc-events" ]
}
check() { grep -Fq "$1" "$log" || { cat "$log" >&2; exit 1; }; }
failed_save() {
    check '"injection":"fired"'
    check '"fired_count":1'
    check '"code":28'
    check '"preserved":true'
    cmp "$root/data/value" /replay/data/value
    cmp "$root/data/attempt" "$tmp/expected"
    [ ! -e "$root/data/value.tmp" ]
}

# Same binary without the adapter, and a successful synthetic run.
fresh
expect 0 run "$root" -- /bin/save
grep -q '^saved ' "$root/data/value"
fresh
printf '1700000000 sample=2a\n' >"$tmp/expected"
expect 0 record "$root" "$tmp/success.json" --time 1700000000 --random 42
check '"injection":"disabled"'
check '"preserved":false'
[ "$(cat "$root/data/value")" = 'saved 1700000000 sample=2a' ]
cmp "$root/data/attempt" "$tmp/expected"
fresh
expect 0 replay "$root" "$tmp/success.json"
check '"replay_match":true'

# Rename is not a write to /data/value. Neither of the other files is selected.
cp "$root/data/value" "$tmp/saved"
fresh
echo '{"target":"/data/value","nth_write":1,"fault":"EIO","count":2}' >"$scenario"
expect 3 inject "$root" --time 1700000000 --random 42 --scenario "$scenario"
check '"injection":"not-fired"'
check '"fired_count":0'
check '"code":0'
if grep -Fq '"op":"write"' "$log"; then exit 1; fi
cmp "$root/data/value" "$tmp/saved"
cmp "$root/data/attempt" "$tmp/expected"
echo 'EIO /data/value nth_write=1 fired_count=0: attempt and saved bytes unchanged'

# Switch only the target: save stops on the audit write, before opening value.tmp.
fresh
sed 's|/data/value|/data/attempt|' "$scenario" >"$tmp/audit.json"
expect 1 inject "$root" --time 1700000000 --random 42 --scenario "$tmp/audit.json"
check '"injection":"fired"'
check '"fired_count":1'
check '"result":-5'
check '"code":1'
check '"preserved":true'
[ -f "$root/data/attempt" ] && [ ! -s "$root/data/attempt" ] || exit 1
[ ! -e "$root/data/value.tmp" ]
cmp "$root/data/value" /replay/data/value
echo 'EIO /data/attempt nth_write=1 fired_count=1: result=-5, original preserved'

# Two real one-byte writes and then a full remainder. The first selected write
# and the write to /data/attempt must both be unaffected.
fresh
echo '{"target":"/data/value.tmp","nth_write":2,"fault":"short_write","count":2}' >"$scenario"
expect 0 record "$root" "$tmp/short.json" --time 1700000000 --random 42 --scenario "$scenario"
check '"injection":"fired"'
check '"fired_count":2'
grep -Fq "\"scenario\":$(cat "$scenario")" "$tmp/short.json"
grep -Fq '{"op":"write","size":6,"result":6,"injected":false},{"op":"write","size":21,"result":1,"injected":true},{"op":"write","size":20,"result":1,"injected":true},{"op":"write","size":19,"result":19,"injected":false}]' "$tmp/short.json"
cmp "$root/data/value" "$tmp/saved"
cmp "$root/data/attempt" "$tmp/expected"
fresh
expect 4 replay "$root" "$tmp/short.json" --scenario "$tmp/audit.json"
check 'first discrepancy: scenario'
[ ! -e "$root/data/attempt" ]
expect 0 replay "$root" "$tmp/short.json" --scenario "$scenario"
check '"replay_match":true'
check '"fired_count":2'
cmp "$root/data/value" "$tmp/saved"
cmp "$root/data/attempt" "$tmp/expected"
echo 'short_write /data/value.tmp nth_write=2 fired_count=2: 6/6, 1/21, 1/20, 19/19; replay and both files match'

# Changing only count must release the remainder one attempt earlier.
fresh
sed 's/"count":2/"count":1/' "$scenario" >"$tmp/once.json"
expect 0 inject "$root" --time 1700000000 --random 42 --scenario "$tmp/once.json"
check '"fired_count":1'
check '"result":20'
cmp "$root/data/value" "$tmp/saved"
cmp "$root/data/attempt" "$tmp/expected"

# Same target and trigger, different fault. The first error stops save even
# with count=2. Replaying without a file must reuse the recorded rule.
fresh
sed 's/short_write/EIO/' "$scenario" >"$tmp/eio.json"
expect 1 record "$root" "$tmp/error.json" --time 1700000000 --random 42 --scenario "$tmp/eio.json"
check '"fired_count":1'
grep -Fq '{"op":"write","size":6,"result":6,"injected":false},{"op":"write","size":21,"result":-5,"injected":true}]' "$tmp/error.json"
cmp "$root/data/attempt" "$tmp/expected"
cmp "$root/data/value" /replay/data/value
fresh
expect 1 replay "$root" "$tmp/error.json"
check '"replay_match":true'
check '"fired_count":1'
cmp "$root/data/attempt" "$tmp/expected"
echo 'EIO /data/value.tmp nth_write=2 fired_count=1: result=-5, attempt unaffected, replay matches'

# Reject invalid rules before launching the fixture, including paths outside
# the allowlist and arithmetic that would overflow the 32-bit write index.
fresh
for change in 's|/data/value.tmp|/etc/passwd|' 's|/data/value.tmp|/data/../data/attempt|' \
    's|/data/value.tmp|/data/.conc-events|' 's/short_write/unknown/' \
    's/nth_write":2/nth_write":0/' 's/count":2/count":0/' 's/count":2/count":-1/' \
    's/count":2/count":4294967295/' 's/,"count":2//' 's/}/,"extra":1}/' \
    's/"short_write"/{"EIO":null}/' 's/}/,"count":1}/'; do
    sed "$change" "$scenario" >"$tmp/invalid"
    expect 2 inject "$root" --time 1 --random 42 --scenario "$tmp/invalid"
done
echo '["/data/value.tmp",2,"EIO",1]' >"$tmp/invalid"
expect 2 inject "$root" --time 1 --random 42 --scenario "$tmp/invalid"
expect 2 inject "$root" --time 1 --random 42 --scenario "$scenario" --enospc 1
[ ! -e "$root/data/attempt" ]
ln -s value "$root/data/value.tmp"
expect 125 inject "$root" --time 1 --random 42 --scenario "$scenario"
check 'expected regular file: /data/value.tmp'
[ ! -e "$root/data/attempt" ]
fresh
mv "$root/data" "$tmp/outside"
ln -s "$tmp/outside" "$root/data"
expect 125 inject "$root" --time 1 --random 42 --scenario "$scenario"
check 'expected real /data directory'
[ "$(ls -A "$tmp/outside")" = value ]

# The first write to /data/attempt must not count. Only value.tmp is selected.
fresh
expect 28 inject "$root" --time 1700000000 --random 42 --enospc 1
failed_save
fresh
expect 3 inject "$root" --time 1700000000 --random 42 --enospc 3
check '"injection":"not-fired"'
check '"code":0'
check '"preserved":false'
fresh
expect 2 inject "$root" --time 1 --random 42 --enospc 0
expect 2 record "$root" "$trace" --time 1 --random 256
[ ! -e "$root/data/attempt" ]
expect 28 record "$root" "$trace" --time 1700000000 --random 42 --enospc 2
failed_save
# Same initial hashes (including the executable) on the successful and failed saves.
[ "$(sed 's/,"target":.*//' "$trace")" = "$(sed 's/,"target":.*//' "$tmp/success.json")" ]
grep -Fq '"events":[{"op":"clock","seconds":1700000000},{"op":"rand","byte":42},{"op":"write","size":6,"result":6,"injected":false},{"op":"write","size":21,"result":-28,"injected":true}]' "$trace"
if grep -Eq 'do-not-record-this|CONC_HOST_ONLY|original|sample=|LD_PRELOAD' "$trace"; then exit 1; fi
echo 'ENOSPC /data/value.tmp nth_write=2 fired_count=1: result=-28, attempt unaffected, original preserved'

# Require match evidence as well as the child status. Rehash both files independently.
i=0
while [ "$i" -lt 10 ]; do
    fresh
    expect 28 replay "$root" "$trace"
    check '"replay_match":true'
    failed_save
    for file in value attempt; do
        digest=$(sha256sum "$root/data/$file")
        grep -Fq "\"/data/$file\":\"${digest%% *}\"" "$trace"
    done
    i=$((i + 1))
done

# Different initial state must be rejected before execution.
fresh
echo different >"$root/data/value"
expect 4 replay "$root" "$trace"
check 'first discrepancy: initial /data/value'
[ ! -e "$root/data/attempt" ]
# A mismatched request stops delivery at the first wrong event.
fresh
sed 's/"op":"rand","byte":42/"op":"clock","seconds":1/' "$trace" >"$tmp/changed"
expect 4 replay "$root" "$tmp/changed"
check 'first discrepancy: event 2'
check 'Unexpected'
[ ! -e "$root/data/attempt" ]
fresh
sed 's/"size":6/"size":7/' "$trace" >"$tmp/changed"
expect 4 replay "$root" "$tmp/changed"
check 'first discrepancy: event 3'
check 'Unexpected'
# A changed input of the same length must actually be supplied to the app.
fresh
sed 's/"byte":42/"byte":43/' "$trace" >"$tmp/changed"
expect 4 replay "$root" --audit "$tmp/mismatch.audit" "$tmp/changed"
check 'first discrepancy: output /data/attempt'
grep -q '"verified":true' "$tmp/mismatch.audit"
[ "$(cat "$root/data/attempt")" = '1700000000 sample=2b' ]
fresh
sed 's/"code":28/"code":0/' "$trace" >"$tmp/changed"
expect 4 replay "$root" "$tmp/changed"
check 'first discrepancy: exit expected 0, got 28'
echo 'save, scoped ENOSPC, non-fired, 10 matching replays and negative controls: OK'

# A failed exclusive reservation must not clean up anyone else's data.
for name in .conc-events .conc-original attempt value.tmp; do
    fresh
    printf 'keep\n' >"$root/data/$name"
    got=0
    "$conc" record "$root" "$tmp/rejected" --time 1 --random 2 >"$log" 2>&1 || got=$?
    [ "$got" = 125 ]
    [ "$(cat "$root/data/$name")" = keep ]
    [ ! -e "$tmp/rejected" ]
    cmp /replay/data/value "$root/data/value"
done

fresh
mv "$root/data/value" "$tmp/original"
expect 125 record "$root" "$tmp/rejected" --time 1 --random 2
check 'need clean save fixture'
[ -z "$(ls -A "$root/data")" ]
[ ! -e "$tmp/rejected" ]

fresh
ln -s missing "$root/data/.conc-original"
expect 125 record "$root" "$tmp/rejected" --time 1 --random 2
[ -L "$root/data/.conc-original" ] && [ ! -e "$root/data/attempt" ] || exit 1
[ ! -e "$tmp/rejected" ]

# A missing audit is a caller error, not a failed run or replay mismatch.
fresh
echo '{"access":{},"service":{"port":9000,"dns":true,"dns_expect":"127.0.0.1"}}' >"$tmp/dns"
expect 2 record "$root" --config "$tmp/dns" "$tmp/rejected" --time 1 --random 2
check 'service.dns_expect requires audit'
expect 2 replay "$root" --config "$tmp/dns" "$trace"
check 'service.dns_expect requires audit'
[ ! -e "$tmp/rejected" ]
[ "$(ls -A "$root/data")" = value ]
cmp /replay/data/value "$root/data/value"

# A real alias must still fail the writable grant check before save runs.
policy=$tmp/access.json
echo '{"access":{"write":["/data"],"execute":["/bin","/lib"]}}' >"$policy"
fresh
chown 0:0 "$root/data"
ln "$root/data/value" "$tmp/alias"
expect 125 record "$root" --config "$policy" --audit "$tmp/refused.audit" "$tmp/rejected" --time 1 --random 2
check 'hard link in writable grant'
[ "$(ls -A "$root/data")" = value ]
[ "$(stat -c %h "$root/data/value")" = 2 ]
cmp /replay/data/value "$tmp/alias"
[ ! -e "$tmp/rejected" ]

. /tests/stop-supervisor.inc

# Interrupt only after rename. Retry without cleanup.
interrupt_save() {
    signal=$1
    shift
    published=$(ls -1A "$out")
    fresh
    cp /save-delayed "$root/bin/save"
    chmod +x "$root/bin/save"
    chown 0:0 "$root/data"
    chown 65534:65534 "$root/data/value"
    chmod 640 "$root/data/value"
    before=$(stat -c '%u:%g:%a:%y:%h' "$root/data/value")
    "$conc" "$@" >"$log" 2>&1 &
    runner=$!
    i=0
    until grep -q '^saved ' "$root/data/value"; do
        [ "$i" -lt 200 ] || { wait "$runner" || :; exit 1; }
        sleep 0.01
        i=$((i + 1))
    done
    visible=$(ls -1A "$root/data")
    if [ "$signal" = STOP ]; then
        stop_supervisor "$1"
    else
        kill -"$signal" "$runner"
    fi
    got=0
    wait "$runner" || got=$?
    [ "$got" = 125 ]
    check 'interrupted'
    [ "$(ls -1A "$out")" = "$published" ]
    [ "$visible" = "$(printf '.conc-events\nattempt\nvalue')" ]
    cmp /replay/data/value "$root/data/value"
    [ "$(stat -c '%u:%g:%a:%y:%h' "$root/data/value")" = "$before" ]
    [ "$(ls -A "$root/data")" = value ]
    [ ! -e "$out/$1.audit" ]
    if [ "$1" = record ]; then
        [ ! -e "$retry" ]
    else
        cmp "$out/recorded" "$retry"
    fi
    expect 0 "$@"
    grep -q '"verified":true' "$out/$1.audit"
    cmp "$root/data/attempt" "$tmp/expected"
}
# The supervisor changes cwd before verifying the selected rootfs.
cd "$tmp"
for study in outer stopped; do
    out=$tmp/$study
    mkdir "$out"
    retry=$out/retry.json
    case $study in
        outer) record_signal=TERM; replay_signal=INT ;;
        stopped) record_signal=STOP; replay_signal=STOP ;;
    esac
    interrupt_save "$record_signal" record ./root --config "$policy" --audit "$out/record.audit" "$retry" --time 1700000000 --random 42
    cp "$retry" "$out/recorded"
    interrupt_save "$replay_signal" replay ./root --config "$policy" --audit "$out/replay.audit" "$retry"
    check '"replay_match":true'
    cmp "$out/recorded" "$retry"
done
echo 'save: interrupted record and replay restored initial data, same invocations succeeded'
