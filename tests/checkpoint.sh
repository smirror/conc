#!/bin/sh
# Only in the disconnected guest. Observe a real stopped continuation via /proc.
set -eu
terra=${1:-/terra}
tmp=$(mktemp -d /tmp/tera-checkpoint.XXXXXX)
runner=
cleanup() {
    if [ -n "$runner" ]; then
        kill -TERM "$runner" 2>/dev/null || :
        wait "$runner" || :
    fi
    rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
base=$tmp/base
out=$tmp/out
mkdir -p "$base/data"
echo 40 > "$base/data/count"
"$terra" checkpoint --help > "$tmp/help"
grep -Fq 'terra checkpoint BASE OUT' "$tmp/help"

# The same invoice utility supports normal batch use and continuation.
# Only the count reaches the snapshot. The actual order history is outside
# every chroot; restored balances must come from the in-memory index.
ledger=$tmp/ledger
history=$tmp/history.tsv
mkdir -p "$ledger/orders"
printf 'apple\t5\t125\npear\t3\t250\napple\t-1\t125\n' > "$history"
printf 'pear\t1\t250\n' > "$ledger/orders/original.tsv"
printf 'apple\t2\t110\nplum\t7\t45\n' > "$ledger/orders/a.tsv"
printf 'pear\t-2\t250\n' > "$ledger/orders/b.tsv"
invoice() {
    results=$tmp/$1
    "$terra" checkpoint "$ledger" "$results" -- /invoice --split "$history"
    [ "$(cat "$results/snapshot/progress")" = 3 ]
    [ ! -e "$results/snapshot/invoice.tsv" ]
    [ ! -e "$ledger/progress" ]
    for name in original a b; do
        [ ! -e "$results/$name$history" ]
        cmp "$results/snapshot/progress" "$results/$name/progress"
        /invoice "$history" "$ledger/orders/$name.tsv" > "$tmp/full"
        cmp "$tmp/full" "$results/$name/invoice.tsv"
        /invoice "$ledger/orders/$name.tsv" > "$tmp/late"
        if cmp -s "$tmp/late" "$tmp/full"; then exit 1; fi
    done
}
invoice sale
printf 'apple\t6\t720\npear\t3\t750\nplum\t7\t315\n' > "$tmp/want-sale"
printf 'apple\t4\t500\npear\t1\t250\n' > "$tmp/returns"
cmp "$tmp/want-sale" "$tmp/sale/a/invoice.tsv"
cmp "$tmp/returns" "$tmp/sale/b/invoice.tsv"
# Exchange the two input files: output must follow the order data, not the ID.
mv "$ledger/orders/a.tsv" "$tmp/swap"
mv "$ledger/orders/b.tsv" "$ledger/orders/a.tsv"
mv "$tmp/swap" "$ledger/orders/b.tsv"
invoice exchanged
cmp "$tmp/sale/a/invoice.tsv" "$tmp/exchanged/b/invoice.tsv"
cmp "$tmp/sale/b/invoice.tsv" "$tmp/exchanged/a/invoice.tsv"
echo 'invoice: heap-only history, sale/returns after restore match full recomputation; swapped inputs swap results, late-only controls differ'
echo malformed > "$ledger/orders/b.tsv"
if "$terra" checkpoint "$ledger" "$tmp/invalid" -- /invoice --split "$history" > "$tmp/invoice-log" 2>&1; then exit 1; fi
grep -q 'invalid order line' "$tmp/invoice-log"
[ ! -e "$tmp/invalid" ]
echo 'invoice: malformed order during second restore rolled back both branches'

parent() { awk '/^PPid:/ {print $2}' "/proc/$1/status"; }

stopped() {
    i=0
    while [ "$i" -lt 200 ]; do
        if [ -s "$out/$1/pid" ]; then
            pid=$(cat "$out/$1/pid")
            if grep -q '^State:.*T (stopped)' "/proc/$pid/status"; then return; fi
        fi
        sleep 0.02
        i=$((i + 1))
    done
    cat "$tmp/log" >&2
    exit 1
}

# Pause the original after the checkpoint, then the first restored process.
# Remove the actual exec path before any restore is authorized.
inspect() {
    cp /counter "$tmp/app"
    "$terra" checkpoint "$base" "$out" -- "$tmp/app" inspect > "$tmp/result" 2> "$tmp/log" &
    runner=$!
    stopped original
    original=$pid
    [ "$(parent "$original")" = "$runner" ]
    [ "$(readlink "/proc/$original/root")" = "$out/original" ]
    [ "$(cat "$out/original/data/count")" = 141 ]
    [ "$(cat "$out/snapshot/data/count")" = 41 ]
    [ ! -e "$out/a" ]
    [ ! -e "$out/b" ]
    rm "$tmp/app"
    kill -CONT "$original"
    stopped a
    a=$pid
    [ ! -e "/proc/$original" ]
    keeper=$(parent "$a")
    [ "$(parent "$keeper")" = "$runner" ]
    [ "$(readlink "/proc/$a/root")" = "$out/a" ]
    [ "$(readlink "/proc/$a/exe")" = "$tmp/app (deleted)" ]
    [ "$(readlink "/proc/$keeper/exe")" = "$tmp/app (deleted)" ]
    [ ! -e "$out/b" ]
}

inspect
kill -CONT "$a"
stopped b
b=$pid
[ ! -e "/proc/$a" ]
[ "$(parent "$b")" = "$keeper" ]
[ "$(readlink "/proc/$b/root")" = "$out/b" ]
[ "$(readlink "/proc/$b/exe")" = "$tmp/app (deleted)" ]
kill -CONT "$b"
wait "$runner" || { cat "$tmp/log"; exit 1; }
runner=
[ "$(printf '%s\n' "$original" "$keeper" "$a" "$b" | sort -u | wc -l)" -eq 4 ]
for pid in "$original" "$keeper" "$a" "$b"; do [ ! -e "/proc/$pid" ]; done
for pair in original:$original keeper:$keeper a:$a b:$b; do
    grep -Fq "\"${pair%:*}\":${pair#*:}" "$tmp/result"
done
[ "$(wc -l < "$tmp/log")" -eq 1 ]
nonce=$(sed -n "s/^start pid=$original nonce=\([0-9a-f]*\)$/\1/p" "$tmp/log")
[ "${#nonce}" -eq 32 ]
[ "$(find "$out/snapshot" -type f)" = "$out/snapshot/data/count" ]
for root in original a b; do [ "$(cat "$out/$root/nonce")" = "$nonce" ]; done
[ "$(cat "$out/a/data/count")" = 51 ]
[ "$(cat "$out/b/data/count")" = 61 ]
[ "$(cat "$out/original/data/count")" = 141 ]
[ "$(cat "$out/snapshot/data/count")" = 41 ]
[ "$(cat "$base/data/count")" = 40 ]
cat "$tmp/result"
echo 'checkpoint: one startup, executable unlinked, original gone, same 128-bit heap nonce; base=40 snapshot=41 original=141 a=51 b=61'
if "$terra" checkpoint "$base" "$out" -- /counter 2> "$tmp/collision"; then exit 1; fi
[ "$(cat "$out/a/data/count")" = 51 ]
rm -rf "$out"

reject() {
    expected=$1
    shift
    code=0
    "$terra" checkpoint "$base" "$out" -- "$@" > "$tmp/result" 2> "$tmp/log" || code=$?
    [ "$code" = 125 ]
    grep -Fq "$expected" "$tmp/log" || { cat "$tmp/log"; exit 1; }
    [ ! -s "$tmp/result" ]
    [ ! -e "$out" ]
    [ "$(cat "$base/data/count")" = 40 ]
    for pid in $(sed -n 's/^start pid=\([0-9]*\) .*/\1/p' "$tmp/log"); do [ ! -e "/proc/$pid" ]; done
}
reject 'channel closed early' /bin/busybox true
reject 'close application files' /counter open
reject 'unsupported checkpoint file' /counter link
reject 'checkpoint b: exit status: 42' /counter fail

# Both failures leave a stopped restore for the subreaper to terminate.
rollback() {
    code=0
    wait "$runner" || code=$?
    runner=
    [ "$code" = 125 ]
    grep -Fq "$1" "$tmp/log" || { cat "$tmp/log"; exit 1; }
    [ ! -s "$tmp/result" ]
    [ ! -e "$out" ]
    [ ! -e "/proc/$keeper" ]
    [ ! -e "/proc/$a" ]
    [ "$(cat "$base/data/count")" = 40 ]
}
inspect
kill -TERM "$runner"
rollback 'checkpoint interrupted'
inspect
kill -KILL "$keeper"
rollback 'channel closed early'
echo 'checkpoint: rejected non-cooperation, open file and symlink; failed restore, interruption and keeper loss reaped and rolled back: OK'

# Relocating OUT is outside the contract. Never delete the replacement or
# follow the relocated directory when rolling back an interrupted restore.
inspect
mv "$out" "$tmp/live-moved"
mkdir "$out"
echo keep > "$out/unrelated"
kill -TERM "$runner"
code=0
wait "$runner" || code=$?
runner=
[ "$code" = 125 ]
grep -Fq 'checkpoint interrupted; checkpoint cleanup: remove OUT: checkpoint OUT replaced' "$tmp/log"
[ ! -s "$tmp/result" ]
[ ! -e "/proc/$keeper" ] && [ ! -e "/proc/$a" ] || exit 1
[ "$(cat "$out/unrelated")" = keep ]
[ "$(cat "$tmp/live-moved/snapshot/data/count")" = 41 ]

# A successful durable writer must not publish a manifest in a replacement.
out=$tmp/save-replaced
code=0
"$terra" checkpoint save "$base" "$out" -- /writer relocate > "$tmp/result" 2> "$tmp/log" || code=$?
[ "$code" = 125 ]
grep -Fq 'checkpoint OUT replaced' "$tmp/log"
[ ! -s "$tmp/result" ]
[ ! -e "$out/manifest.json" ]
[ "$(cat "$out/unrelated")" = keep ]
[ "$(cat "$out.moved/snapshot/state")" = synthetic ]
echo 'checkpoint: interrupted restore and successful writer both preserved replacement OUT'
out=$tmp/retry

# A writer may exit successfully or fail before its worker. The live case
# leaves the writer and worker in different groups until the session expires.
uptime_seconds() { awk '{print $1}' /proc/uptime; }
changed_group() {
    mode=$1
    expected=$2
    shift 2
    start=$(uptime_seconds)
    code=0
    "$terra" checkpoint "$@" "$base" "$out" -- /writer "$mode" > "$tmp/result" 2> "$tmp/log" || code=$?
    end=$(uptime_seconds)
    [ "$code" = 125 ]
    grep -Fq "$expected; checkpoint cleanup: child changed process group" "$tmp/log" || { cat "$tmp/log"; exit 1; }
    if grep -q 'cleanup incomplete' "$tmp/log"; then cat "$tmp/log"; exit 1; fi
    [ ! -s "$tmp/result" ]
    [ ! -e "$out" ]
    [ "$(cat "$base/data/count")" = 40 ]
    for role in writer worker; do
        pid=$(sed -n "s/^$role=\([0-9]*\)$/\1/p" "$tmp/log")
        [ -n "$pid" ] && [ ! -e "/proc/$pid" ] || exit 1
    done
    awk -v start="$start" -v end="$end" -v mode="$mode" 'BEGIN {
        elapsed = end - start
        print "checkpoint: " mode ", changed group reaped in " elapsed "s"
        exit !(mode == "stall" ? elapsed >= 9 && elapsed < 11 : elapsed < 3)
    }'
}
changed_group normal 'unexpected checkpoint worker' save
changed_group abnormal 'checkpoint save: exit status: 42' save
changed_group stall 'checkpoint deadline exceeded'
# Same output path remains usable after rollback.
"$terra" checkpoint save "$base" "$out" -- /writer clean > "$tmp/result" 2> "$tmp/log"
[ "$(cat "$out/snapshot/state")" = synthetic ]
[ -s "$out/manifest.json" ]
grep -Fq '"operation":"save"' "$tmp/result"
