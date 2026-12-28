#!/bin/sh
# Paired runs of the same applications on an offline Linux arm64 guest.
set -eu
conc=$1
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM
root=$work/root
cp -a /apps "$root"
chmod u+w "$root"
mkdir "$root/proc" "$root/scratch" "$root/input" "$root/out"
printf 'previous result\n' > "$work/original"

metadata() {
    stat -c '%n:%i:%u:%g:%a:%s:%y:%z' "$@"
}

inputs() {
    metadata "$root/input" "$root/input"/*
    sha256sum "$root/input"/*
}

# Keep each pair's argv, grants, input and existing output fixed. Only the
# specified config field changes. A launch error is not an application failure.
pair() {
    app=$1; normal=$2; fault=$3; success=$4; failure=$5
    shift 5
    inputs > "$work/before"
    for mode in baseline fault; do
        cp "$work/original" "$root/out/result"
        if [ "$mode" = baseline ]; then
            scenario=$normal
            expected=0
            echo "$success" > "$work/stdout"
            : > "$work/stderr"
            result=$work/expected
        else
            scenario=$fault
            expected=1
            : > "$work/stdout"
            echo "$failure" > "$work/stderr"
            result=$work/original
            metadata "$root/out/result" > "$work/previous"
        fi
        cat > "$work/config" <<JSON
{"access":{"read":["/input"],"write":[$writes],"execute":["/usr","/lib"]},"timeout_ms":10000,$scenario}
JSON
        audit=$work/$app-$mode.json
        status=0
        "$conc" run "$root" --config "$work/config" --audit "$audit" -- "$@" \
            > "$work/out" 2> "$work/err" || status=$?
        echo "$app $mode: $scenario exit=$status"
        cat "$work/out" "$work/err"
        [ "$status" = "$expected" ]
        grep -Fq '"verified":true' "$audit"
        grep -Fq '"property":"access.read"' "$audit"
        cmp "$work/stdout" "$work/out"
        cmp "$work/stderr" "$work/err"
        inputs > "$work/after"
        cmp "$work/before" "$work/after"
        [ "$(find "$root/out" "$root/scratch" -mindepth 1)" = "$root/out/result" ]
        [ -f "$root/out/result" ] && [ ! -L "$root/out/result" ] || exit 1
        cmp "$result" "$root/out/result"
        if [ "$mode" = fault ]; then
            metadata "$root/out/result" > "$work/current"
            cmp "$work/previous" "$work/current"
        fi
    done
    rm "$root/input"/* "$root/out/result"
    echo "$app: input preserved; output replaced only on success; no leftover files"
}

writes='"/out","/scratch"'
awk 'BEGIN { for (i=0; i<8192; i++) print "sample log line" }' > "$work/expected"
gzip -c "$work/expected" > "$root/input/log.gz"
pair Python '"scratch_bytes":1048576' '"scratch_bytes":65536' \
    'unpacked 131072 bytes' 'unpack: [Errno 28] No space left on device' \
    /usr/bin/python3.12 -B /usr/bin/unpack.py /input/log.gz /scratch /out/result

writes='"/out"'
echo 'http://127.0.0.1:8080/' > "$root/input/url"
echo ok > "$work/expected"
pair Node.js '"service":{"port":8080,"disconnect":false}' '"service":{"port":8080,"disconnect":true}' \
    'downloaded 3 bytes' 'mirror: ECONNRESET' \
    /usr/bin/node /usr/bin/mirror.mjs /input/url /out/result

echo +pids > /sys/fs/cgroup/cgroup.subtree_control
echo 'red blue red' > "$root/input/a"
echo 'Blue green' > "$root/input/b"
printf 'blue\t2\ngreen\t1\nred\t2\n' > "$work/expected"
pair Rust '"limits":{"pids":4}' '"limits":{"pids":1}' \
    '3 distinct words' 'wordcount: Resource temporarily unavailable (os error 11)' \
    /usr/bin/wordcount /out/result /input/a /input/b
