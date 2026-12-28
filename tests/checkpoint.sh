#!/bin/sh
# Only in the disconnected guest. Observe a real stopped continuation via /proc.
set -eu
tera=${1:-/tera}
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
"$tera" checkpoint --help > "$tmp/help"
grep -Fq 'tera checkpoint BASE OUT' "$tmp/help"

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
    "$tera" checkpoint "$base" "$out" -- "$tmp/app" inspect > "$tmp/result" 2> "$tmp/log" &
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
if "$tera" checkpoint "$base" "$out" -- /counter 2> "$tmp/collision"; then exit 1; fi
[ "$(cat "$out/a/data/count")" = 51 ]
rm -rf "$out"

reject() {
    expected=$1
    shift
    code=0
    "$tera" checkpoint "$base" "$out" -- "$@" > "$tmp/result" 2> "$tmp/log" || code=$?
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
