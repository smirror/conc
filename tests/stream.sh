#!/bin/sh
# Only in the offline Linux guest with /stream staged by stream-assets.py.
set -eu
terra=${1:-/terra}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
root=$tmp/root
trace=$tmp/count.json
log=$tmp/log
cp -a /stream "$root"
chmod u+w "$root" "$root/data"
export TERA_HOST_ONLY=not-part-of-the-input

expect() {
    want=$1
    shift
    got=0
    "$terra" stream "$@" >"$log" 2>&1 || got=$?
    if [ "$got" != "$want" ]; then
        cat "$log" >&2
        echo "expected $want, got $got: $*" >&2
        exit 1
    fi
    [ ! -e "$root/.tera-stream" ]
}
check() { grep -Fq "$1" "${2:-$log}" || { cat "${2:-$log}" >&2; exit 1; }; }
match() {
    check '"replay_match":true'
    check '"events":9'
    check '"stdout":"1 3 5 /data/a\n1 1 301 /data/b\n"'
}

# Compare an ordinary invocation, with a word crossing the read boundary.
printf 'A B\nC' >"$root/data/a"
printf '%0300d\n' 0 >"$root/data/b"
printf '1 3 5 /data/a\n1 1 301 /data/b\n' >"$tmp/expected"
"$terra" run "$root" -- /bin/count /data/a /data/b >"$tmp/direct"
cmp "$tmp/expected" "$tmp/direct"
expect 0 record "$root" "$trace" -- /bin/count /data/a /data/b
check '"replay_match":null'
check '"format":"tera.stream.v1"' "$trace"
check '"stdout":"1 3 5 /data/a\n1 1 301 /data/b\n"'
[ "$(stat -c %a "$trace")" = 600 ]
if grep -q 'not-part-of-the-input' "$trace"; then exit 1; fi
fd=$(sed -n 's/.*"op":"openat","path":"\/data\/a","flags":0,"result":\([0-9]*\)}.*/\1/p' "$trace")
[ "$fd" -ge 3 ]
read_event="{\"op\":\"read\",\"fd\":$fd,\"size\":256,\"result\":"
close_event="{\"op\":\"close\",\"fd\":$fd,\"result\":0}"
check "${read_event}5,\"bytes\":[65,32,66,10,67]},${read_event}0,\"bytes\":[]},$close_event" "$trace"
check "${read_event}256," "$trace"
check "${read_event}45," "$trace"
cp "$trace" "$tmp/original"

# Scatter into two regions. The short reads end in different regions.
scatter=$tmp/scatter.json
"$terra" run "$root" -- /bin/count --readv /data/a /data/b >"$tmp/scattered"
cmp "$tmp/direct" "$tmp/scattered"
expect 0 record "$root" "$scatter" -- /bin/count --readv /data/a /data/b
check '"stdout":"1 3 5 /data/a\n1 1 301 /data/b\n"'
check '"format":"tera.stream.v3"' "$scatter"
check '"inputs":["--readv","/data/a","/data/b"]' "$scatter"
check '"op":"readv"' "$scatter"
check '"lengths":[32,224],"result":5,"bytes":[65,32,66,10,67]' "$scatter"
check '"lengths":[32,224],"result":0,"bytes":[]' "$scatter"
check '"lengths":[32,224],"result":256,' "$scatter"
check '"lengths":[32,224],"result":45,' "$scatter"

# Start at the same byte offset in each file, advancing by the actual result.
positioned=$tmp/positioned.json
printf '1 2 3 /data/a\n1 1 299 /data/b\n' >"$tmp/expected"
"$terra" run "$root" -- /bin/count --offset 2 /data/a /data/b >"$tmp/direct"
cmp "$tmp/expected" "$tmp/direct"
expect 0 record "$root" "$positioned" -- /bin/count --offset 2 /data/a /data/b
check '"format":"tera.stream.v2"' "$positioned"
check '"inputs":["--offset","2","/data/a","/data/b"]' "$positioned"
check '"op":"pread"' "$positioned"
check '"size":256,"offset":2,"result":3,"bytes":[66,10,67]' "$positioned"
check '"offset":5,"result":0,"bytes":[]' "$positioned"
check '"offset":258,"result":43,' "$positioned"
check '"offset":301,"result":0,"bytes":[]' "$positioned"
rm "$root/data/a"
echo changed >"$root/data/b"
expect 0 replay "$root" "$trace"
match
expect 0 replay "$root" "$scatter"
match
expect 0 replay "$root" "$positioned"
check '"replay_match":true'
check '"events":9'
check '"stdout":"1 2 3 /data/a\n1 1 299 /data/b\n"'
[ ! -e "$root/data/a" ] && [ "$(cat "$root/data/b")" = changed ] || exit 1
mv "$root/data" "$tmp/absent"
expect 0 replay "$root" "$trace"
match
expect 0 replay "$root" "$scatter"
match
[ ! -e "$root/data" ]
cmp "$trace" "$tmp/original"
echo 'count: direct output matches; 9 openat/read/close events, 2 matching replays after removal/change and without /data'

# Mismatched requests must stop before supplying the result. A valid change
# to a returned byte must actually reach count and change its computed output.
changed() {
    sed "$1" "${3:-$trace}" >"$tmp/changed"
    expect 4 replay "$root" "$tmp/changed"
    check "first discrepancy: $2"
}
changed 's/"size":256/"size":255/' 'event 2 request'
changed 's|"path":"/data/a"|"path":"/data/b"|' 'event 1 request'
changed 's/65,32,66/65,88,66/' 'stdout'
changed 's/"code":0/"code":1/' 'exit'
changed "s/,$close_event]/]/" 'event 9 request'
changed "s/$close_event]/$close_event,$close_event]/" 'event 10'
changed 's/"offset":258/"offset":257/' 'event 7 request' "$positioned"
changed 's/66,10,67/66,32,67/' 'stdout' "$positioned"
changed 's/],"code"/,{"op":"pread","fd":9,"size":256,"offset":301,"result":0,"bytes":[]}],"code"/' 'event 10' "$positioned"
for edit in 's/"offset":2,/"offset":-1,/' 's/66,10,67/66,67/' 's/tera.stream.v2/tera.stream.v1/' \
    's/"--offset","2"/"--offset","4294967296"/' 's/"--offset","2"/"--offset","-1"/'; do
    sed "$edit" "$positioned" >"$tmp/bad"
    expect 125 replay "$root" "$tmp/bad"
    check 'unsupported stream trace'
done
echo 'pread: changed and missing files, offset mismatch, recomputation, extra event and invalid trace checks: OK'
# Equal total length does not make a different scatter layout equivalent.
changed 's/32,224/224,32/' 'event 2 request' "$scatter"
changed 's/\({"op":"readv"[^}]*"result":0,"bytes":\[\]}\),\({"op":"close"[^}]*}\)/\2,\1/' 'event 3 request' "$scatter"
changed 's/65,32,66/65,88,66/' 'stdout' "$scatter"
changed 's/65,32,66/90,32,66/' 'events sha256' "$scatter"
changed 's/,{"op":"close"[^}]*}],"code"/],"code"/' 'event 9 request' "$scatter"
changed 's/],"code"/,{"op":"readv","fd":9,"lengths":[32,224],"result":0,"bytes":[]}],"code"/' 'event 10' "$scatter"
for edit in 's/32,224/0,256/' 's/32,224/33,224/' 's/32,224/1,1/' 's/32,224/256/' \
    's/32,224/18446744073709551615,1/' 's/65,32,66/65,66/' 's/tera.stream.v3/tera.stream.v1/' \
    's/"--readv"/"--readv","--offset","2"/' 's/"events_sha256":"/"events_sha256":"x/'; do
    sed "$edit" "$scatter" >"$tmp/bad"
    expect 125 replay "$root" "$tmp/bad"
done
echo 'readv: direct equivalent, missing sources, layout, order, bytes, event count and malformed traces: OK'
printf x >>"$root/bin/count"
expect 4 replay "$root" "$trace"
check 'first discrepancy: initial'
cp /stream/bin/count "$root/bin/count"
sed 's/65,32,66/65,66/' "$trace" >"$tmp/bad"
expect 125 replay "$root" "$tmp/bad"
check 'unsupported stream trace'
echo 'request, missing/extra event, returned bytes, status, binary and malformed payload checks: OK'

# Real -ENOENT, followed by another open. The same error and status must
# recur after creating the missing file, without reading its new contents.
mv "$tmp/absent" "$root/data"
expect 1 record "$root" "$tmp/missing" -- /bin/count /data/a /data/b
check '"op":"openat","path":"/data/a","flags":0,"result":-2' "$tmp/missing"
echo now-present >"$root/data/a"
expect 1 replay "$root" "$tmp/missing"
check '"code":1'
check '"replay_match":true'
check '"stdout":"1 1 8 /data/b\n"'
check 'No such file or directory'
echo 'real openat -ENOENT replayed after file creation: exit 1, subsequent count matches'

reject() {
    want_code=$1
    shift
    expect "$want_code" record "$root" "$tmp/rejected" -- "$@"
    [ ! -e "$tmp/rejected" ]
}
reject 2 /bin/save /data/a
check 'Usage: terra stream record'
reject 2 /bin/count --readv
reject 2 /bin/count --readv --offset 2 /data/a
reject 2 /bin/count --offset 2 --readv /data/a
reject 2 /bin/count --readv --readv /data/a
reject 2 /bin/count --offset -1 /data/a
reject 2 /bin/count --offset 4294967296 /data/a
reject 2 /bin/count --offset 2
reject 2 /bin/count /data/../bin/count
reject 2 /bin/count /data/a /data/a /data/a /data/a /data/a
ln -s a "$root/data/link"
mkfifo "$root/data/pipe"
reject 125 /bin/count /data/link
reject 125 /bin/count /data/pipe
expect 125 record "$root" "$root/inside" -- /bin/count /data/a
[ ! -e "$root/inside" ]
expect 125 record "$root" "$trace" -- /bin/count /data/b
cmp "$trace" "$tmp/original"
# Maximal full reads with three-digit byte values, then one byte too many.
dd if=/dev/zero bs=256 count=61 2>/dev/null | tr '\000' '\377' >"$root/data/big"
expect 0 record "$root" "$tmp/max" -- /bin/count /data/big
check '"events":64'
printf x >>"$root/data/big"
expect 0 replay "$root" "$tmp/max"
check '"replay_match":true'
check '"stdout":"0 1 15616 /data/big\n"'
reject 125 /bin/count /data/big
check 'stream exceeds 64 events'
# Fail after reserving scratch, then ensure pre-existing scratch is untouched.
rmdir "$root/proc"
reject 125 /bin/count /data/a
mkdir "$root/proc"
ln -s "$tmp/original" "$root/.tera-stream"
got=0
"$terra" stream record "$root" "$tmp/rejected" -- /bin/count /data/a >"$log" 2>&1 || got=$?
[ "$got" = 125 ] && [ ! -e "$tmp/rejected" ] && [ -L "$root/.tera-stream" ] || exit 1
cmp "$trace" "$tmp/original"
rm "$root/.tera-stream"
expect 0 replay "$root" "$trace"
match
echo 'unsupported inputs, bounds, no clobber, failed launch and scratch cleanup: OK'

. /tests/stop-supervisor.inc

# Interrupt only after count has flushed stdout. Retry without cleanup.
interrupt_stream() {
    signal=$1
    shift
    published=$(ls -1A "$out")
    "$terra" stream "$@" >"$log" 2>&1 &
    runner=$!
    i=0
    while [ ! -s "$root/.tera-stream/stdout" ]; do
        [ "$i" -lt 200 ] || { wait "$runner" || :; exit 1; }
        sleep 0.01
        i=$((i + 1))
    done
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
    [ ! -e "$root/.tera-stream" ]
    cmp "$tmp/input" "$root/data/retry"
    if [ "$1" = record ]; then
        [ ! -e "$retry" ]
    else
        cmp "$out/recorded" "$retry"
    fi
    expect 0 "$@"
}
cp /count-delayed "$root/bin/count"
chmod +x "$root/bin/count"
printf 'retry\n' >"$tmp/input"
cp "$tmp/input" "$root/data/retry"
for study in outer stopped; do
    out=$tmp/$study
    mkdir "$out"
    retry=$out/retry.json
    case $study in
        outer) record_signal=TERM; replay_signal=INT ;;
        stopped) record_signal=STOP; replay_signal=STOP ;;
    esac
    interrupt_stream "$record_signal" record "$root" "$retry" -- /bin/count /data/retry
    cp "$retry" "$out/recorded"
    interrupt_stream "$replay_signal" replay "$root" "$retry"
    check '"replay_match":true'
    cmp "$out/recorded" "$retry"
done
echo 'stream: interrupted record and replay cleaned up, same invocations succeeded'
