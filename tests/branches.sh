#!/bin/sh
# As root in a disposable Linux VM: /bin/busybox sh tests/branches.sh /terra
set -eu
export LC_ALL=C
conc=${1:-/terra}
bb=/bin/busybox
root=$($bb mktemp -d /tmp/conc-branches.XXXXXX)
base=$root/base
a=$root/a
b=$root/b
left=
right=
branch() { "$conc" branch "$@"; }
cleanup() {
    if [ -n "$left" ]; then wait "$left" || :; fi
    if [ -n "$right" ]; then wait "$right" || :; fi
    for dir in "$a" "$b"; do
        if [ -d "$dir" ]; then branch discard "$dir" || :; fi
    done
    # Never recursively remove a tree that may still contain a mount.
    if [ -e "$a" ] || [ -e "$b" ] || $bb grep -Fq " $root/" /proc/self/mountinfo; then
        echo "inspect retained workspace: $root" >&2
        exit 1
    fi
    $bb rm -rf "$root"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

reject() {
    if branch "$@" >"$root/out" 2>"$root/err"; then
        echo "unexpected success: branch $*" >&2
        exit 1
    fi
}

filesystem=$($bb awk '$2 == "/" { root=$3 } $2 == "/tmp" { tmp=$3 } END { print (tmp ? tmp : root) }' /proc/mounts)
$bb mkdir -p "$base/bin" "$base/proc"
$bb cp "$bb" "$base/bin/busybox"
echo old >"$base/state"
echo keep >"$base/gone"
$bb ln -s "$base" "$root/alias"
reject create "$base" "$root/alias/nested"
reject discard "$base"
[ ! -e "$base/nested" ]
branch create "$base" "$a" >"$root/a.json"
branch create "$base" "$b" >"$root/b.json"
reject create "$base" "$a"
$bb ln -s "$a" "$root/link"
reject discard "$root/link"
echo keep >"$a/unexpected"
reject discard "$a"
[ "$($bb cat "$a/unexpected")" = keep ]
$bb rm "$a/unexpected"
[ "$(branch diff "$a")" = '{}' ]
[ "$(branch diff "$b")" = '{}' ]

# Both PID 1s must write the same path and rendezvous before either can save.
trial='
    echo "$1" > /tag
    i=0
    while [ ! -e /go ]; do
        i=$((i + 1))
        [ "$i" -lt 200 ] || exit 90
        /bin/busybox sleep 0.05
    done
    /bin/busybox rm /go
    echo new > /save.tmp
    if [ "$1" = normal ]; then
        /bin/busybox mv /save.tmp /state
        /bin/busybox rm /gone
    else
        # A regular file as the parent forces ENOTDIR, preserving the old file.
        if /bin/busybox mv /save.tmp /state/next; then exit 91; fi
        exit 42
    fi
'
"$conc" run "$a/merged" -- /bin/busybox sh -ec "$trial" sh normal &
left=$!
"$conc" run "$b/merged" -- /bin/busybox sh -ec "$trial" sh fault 2>"$root/fault.log" &
right=$!
i=0
while [ ! -s "$a/merged/tag" ] || [ ! -s "$b/merged/tag" ]; do
    i=$((i + 1))
    [ "$i" -lt 150 ] || exit 1
    $bb sleep 0.05
done
[ "$($bb cat "$a/merged/tag")" = normal ]
[ "$($bb cat "$b/merged/tag")" = fault ]
[ ! -e "$base/tag" ]
: >"$a/merged/go"
: >"$b/merged/go"
wait "$left"
left=
status=0
wait "$right" || status=$?
right=
[ "$status" -eq 42 ]
[ "$($bb cat "$a/merged/state")" = new ]
[ "$($bb cat "$b/merged/state")" = old ]
[ "$($bb cat "$b/merged/gone")" = keep ]
# A symlink outside the tree must not be traversed by diff or discard.
$bb ln -s "$base" "$a/merged/link"
[ "$(branch diff "$a")" = '{"gone":"deleted","link":"added","state":"modified","tag":"added"}' ]
fault_diff='{"save.tmp":"added","tag":"added"}'
[ "$(branch diff "$b")" = "$fault_diff" ]
branch discard "$a"
[ ! -e "$a" ]
[ "$(branch diff "$b")" = "$fault_diff" ]
branch discard "$b"
[ ! -e "$b" ]
[ "$($bb cat "$base/state")" = old ]
[ "$($bb cat "$base/gone")" = keep ]
[ ! -e "$base/tag" ]
[ ! -L "$base/link" ]

measure() {
    method=$1
    shift
    branch create "$@" "$base" "$a" >"$root/a.json" &
    left=$!
    branch create "$@" "$base" "$b" >"$root/b.json" &
    right=$!
    wait "$left"
    left=
    wait "$right"
    right=
    for dir in "$a" "$b"; do
        [ -x "$dir/merged/bin/busybox" ] && [ -s "$dir/merged/payload" ] || exit 1
    done
    # Exclude the shared lower and its merged views; count both state files.
    if [ "$method" = overlay ]; then
        set -- "$a/upper" "$a/work" "$b/upper" "$b/work"
    else
        set -- "$a/merged" "$b/merged"
    fi
    $bb du -sk "$@" "$a/.conc-branch.json" "$b/.conc-branch.json" >"$root/usage"
    $bb awk -v method="$method" '
        /^\{/ { sub(/^.*"prepare_ns":/, ""); sub(/[^0-9].*$/, ""); t[++n]=$0+0; next }
        { bytes += $1 * 1024 }
        END {
            if (n != 2 || t[1] <= 0 || t[2] <= 0 || bytes <= 0) exit 1
            printf "%s %.0f %.0f %.0f\n", method, t[1], t[2], bytes
        }
    ' "$root/a.json" "$root/b.json" "$root/usage" >>"$root/samples"
    branch discard "$a"
    branch discard "$b"
}

# Skip only the measurements, never functional checks later in the suite.
benchmark() {
    if [ -f /tests/skip-branch-benchmark ]; then
        echo 'branches: benchmark skipped'
        return 0
    fi

    # 32 MiB plus BusyBox, two simultaneous preparations, ten rounds per method.
    $bb dd if=/dev/zero of="$base/payload" bs=1048576 count=32 2>"$root/dd.log"
    $bb du -sk "$base" >"$root/size"
    read -r base_kib rest <"$root/size"
    round=0
    while [ "$round" -lt 10 ]; do
        if [ $((round % 2)) -eq 0 ]; then
            measure overlay
            measure copy --copy
        else
            measure copy --copy
            measure overlay
        fi
        round=$((round + 1))
    done

    # The caller supplies the awk report and its input file.
    $bb awk -v arch="$($bb uname -m)" -v kernel="$($bb uname -r)" -v fs="$filesystem" -v base="$base_kib" "$@"
}

benchmark '
    function insert(m, t, i) {
        i = ++n[m]
        while (i > 1 && times[m,i-1] > t) { times[m,i] = times[m,i-1]; i-- }
        times[m,i] = t
    }
    function report(m) {
        median[m] = (times[m,10] + times[m,11]) / 2
        p95[m] = times[m,19]
        bytes[m] /= 10
        printf "\"%s\":{\"median_ns\":%.1f,\"p95_ns\":%.0f,\"mean_pair_bytes\":%.1f},", m, median[m], p95[m], bytes[m]
    }
    { insert($1, $2); insert($1, $3); bytes[$1] += $4 }
    END {
        if (n["overlay"] != 20 || n["copy"] != 20) exit 1
        printf "{\"parallel_isolation\":true,\"arch\":\"%s\",\"kernel\":\"%s\",", arch, kernel
        printf "\"filesystem\":\"%s\",\"base_bytes\":%.0f,\"parallelism\":2,\"rounds\":10,\"samples_per_method\":20,", fs, base * 1024
        report("overlay"); report("copy")
        saved = bytes["copy"] - bytes["overlay"]
        printf "\"saved_pair_bytes\":%.1f}\n", saved
        if (saved <= 0 || median["overlay"] >= median["copy"] || p95["overlay"] >= p95["copy"]) exit 1
    }
' "$root/samples"

# An already unmounted overlay is discardable, but not a valid empty diff.
branch create "$base" "$a" >"$root/a.json"
echo owned >"$a/merged/marker"
$bb umount "$a/merged"
reject diff "$a"
# A legacy marker lacks the identity of the uncovered directory.
$bb mv "$a/.conc-branch.json" "$root/current-marker"
$bb sed 's/"mountpoint":\[[0-9]*,[0-9]*\],//' "$root/current-marker" >"$a/.conc-branch.json"
reject discard "$a"
$bb mv "$a/.conc-branch.json" "$root/legacy-marker"
$bb mv "$root/current-marker" "$a/.conc-branch.json"
for layer in merged upper work; do
    $bb mv "$a/$layer" "$root/original"
    $bb mkdir "$a/$layer"
    reject discard "$a"
    [ -d "$a/$layer" ]
    $bb mv "$a/$layer" "$root/replacement-$layer"
    $bb mv "$root/original" "$a/$layer"
done
echo keep >"$a/merged/unrelated"
reject discard "$a"
[ "$($bb cat "$a/merged/unrelated")" = keep ]
[ "$($bb cat "$a/upper/marker")" = owned ]
$bb mv "$a/merged/unrelated" "$root/unrelated"
branch discard "$a"
[ ! -e "$a" ]
[ "$($bb cat "$root/unrelated")" = keep ]

# The command succeeds, but its changes cannot be represented in JSON.
# Generate raw bytes inside the guest command, not in the UTF-8 suite.
for kind in filename symlink; do
    out=$root/$kind
    $bb cat >"$root/spec" <<'JSON'
{"count":1,"parallel":1,"cases":[{"command":["/bin/busybox","sh","-ec","bad=$(/bin/busybox printf '\\377'); if [ $0 = filename ]; then : > /bad-$bad; else /bin/busybox ln -s bad-$bad /link; fi","KIND"],"config":{"timeout_ms":3000},"expect":{"exit":0}}]}
JSON
    $bb sed "s/KIND/$kind/" "$root/spec" >"$root/suite"
    status=0
    "$conc" scenario test "$base" "$root/suite" "$out" >"$root/out" 2>"$root/err" || status=$?
    [ "$status" = 125 ]
    result=$out/0001/result.json
    $bb grep -Fq "non-UTF-8 $kind" "$root/err"
    $bb grep -Fq 'branch discarded' "$root/err"
    $bb grep -Fq '"inspection_error":' "$result"
    $bb grep -Fq "non-UTF-8 $kind" "$result"
    $bb grep -Fq '"exit":0' "$result"
    $bb grep -Fq '"matched":false' "$result"
    $bb grep -Fq '"cleanup_ok":true' "$result"
    if $bb grep -qi panic "$root/err" "$out/0001/stderr"; then exit 1; fi
    [ ! -e "$out/0001/.branch" ]
    if $bb grep -Fq " $root/" /proc/self/mountinfo; then exit 1; fi
done
