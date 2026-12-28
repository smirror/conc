#!/bin/sh
# Run in the disposable guest with /replay staged by replay-assets.py.
set -eu
conc=${1:-/conc}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
root=$tmp/root
log=$tmp/report
trace=$tmp/failure.json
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
cat "$log"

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
expect 4 replay "$root" "$tmp/changed"
check 'first discrepancy: output /data/attempt'
[ "$(cat "$root/data/attempt")" = '1700000000 sample=2b' ]
fresh
sed 's/"code":28/"code":0/' "$trace" >"$tmp/changed"
expect 4 replay "$root" "$tmp/changed"
check 'first discrepancy: exit expected 0, got 28'
echo 'save, scoped ENOSPC, non-fired, 10 matching replays and negative controls: OK'
