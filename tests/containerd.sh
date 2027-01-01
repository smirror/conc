#!/bin/sh
# Guest only. Run the upstream TAP suites and an independent shim comparison.
set -eu
terra=${1:-/terra}
busybox=${2:-/bin/busybox}
export PATH=/tests/oci/bin:$PATH
work=$(mktemp -d /tmp/conc-oci.XXXXXX)
root=$work/rootfs
export TMPDIR=$work CONTAINERD_ADDRESS=$work/ctr.sock CONTAINERD_NAMESPACE=conc
runtime_root=$work/runtime/$CONTAINERD_NAMESPACE
runner=
daemon=
cleanup() {
    result=$?
    if [ -n "$runner" ]; then
        kill -KILL "$runner" 2>/dev/null || :
        wait "$runner" 2>/dev/null || :
    fi
    if [ -n "$daemon" ]; then
        if [ "$result" != 0 ]; then
            ctr --timeout 3s tasks kill --signal KILL probe 2>/dev/null || :
            ctr --timeout 3s containers delete probe 2>/dev/null || :
            cat daemon.log >&2
        fi
        kill "$daemon" 2>/dev/null || :
        wait "$daemon" 2>/dev/null || :
    fi
    cd /
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
cd "$work"
mkdir -p "$root/bin" "$root/proc"
cp "$busybox" "$root/bin/busybox"
for applet in sh ls true sleep; do ln -s busybox "$root/bin/$applet"; done

cat >config.json <<EOF
{
  "ociVersion": "1.0.2",
  "root": {"path": "$root"},
  "process": {"user":{"uid":0,"gid":0}, "args":["/bin/sh","/probe"],
              "env":["PATH=/bin:/usr/bin:/sbin:/usr/sbin"], "cwd":"/"},
  "mounts": [{"destination":"/proc","type":"proc","source":"proc"}],
  "linux": {"namespaces":[{"type":"pid"},{"type":"mount"},{"type":"uts"},{"type":"ipc"}]}
}
EOF

# PrepareBundle extracts this archive relative to the test's working directory.
tar -czf rootfs-arm64.tar.gz -C "$root" bin proc
profile=$(cat /tests/oci/profile)
echo "runtime-tools lifecycle profile: $profile"
failed=0
validate() {
    code=0
    RUNTIME=$terra timeout -s KILL 35 "/tests/oci/validation/$1" >tap 2>errors || code=$?
    # tap-go exits zero even on 'not ok'. Require the full pinned plan and
    # reject skips, missing tests, bailouts and setup/cleanup errors on stderr.
    if [ "$code" = 0 ] && [ ! -s errors ] && awk -v count="$2" -v suite="$1" '
        NR == 1 && $0 == "TAP version 13" { header=1; next }
        # The state RFC error formatter prints a second, unindented citation.
        suite == "state" && $0 == "Refer to: https://github.com/opencontainers/runtime-spec/blob/v1.3.0/runtime.md#query-state" && n && !plan { next }
        /^  / { next }
        /^ok [0-9]+ - / && $2 == n+1 && !plan && !/ # (SKIP|TODO)/ { n++; next }
        $0 == "1.." count && n == count && !plan { plan=1; next }
        { bad=1 }
        END { exit !(header && plan && !bad) }
    ' tap; then
        echo "runtime-tools validation/$1: $2 checks OK"
    else
        echo "runtime-tools validation/$1: FAIL (exit $code, expected $2 checks)" >&2
        cat tap >&2
        if [ -s errors ]; then echo 'runtime-tools stderr:' >&2; cat errors >&2; fi
        failed=1
    fi
}
validate create 4
validate state 3
validate kill 5
validate kill_no_effect 1

# Identical payload and rootfs. TERM must reach PID 1; natural exit is a failure.
cat >"$root/probe" <<'EOF'
[ -e /proc/1/status ] || exit 98
trap 'echo stopped; exit 37' TERM
echo "pid=$$"
: > /ready
# A background job would make ash try to open /dev/null inside this tiny rootfs.
i=0
while [ "$i" -lt 100 ]; do
    /bin/busybox sleep 0.2
    i=$((i+1))
done
exit 99
EOF
printf 'pid=1\nstopped\n' >expected
wait_ready() {
    i=0
    while [ ! -f "$root/ready" ]; do
        kill -0 "$runner" && [ "$i" -lt 200 ] || { echo "$1: not ready" >&2; exit 1; }
        i=$((i+1))
        sleep 0.05
    done
}
check_exit() {
    status=0
    wait "$runner" || status=$?
    runner=
    echo "$1: exit $status"
    [ "$status" = 37 ]
    [ ! -e "/proc/$pid" ]
    [ ! -e "$root/proc/1" ]
    if grep -F " $root" /proc/self/mountinfo; then exit 1; fi
}
umask 022
"$terra" run "$root" -- /bin/sh /probe </dev/null >direct &
runner=$!
wait_ready direct
[ "$(stat -c %a "$root/ready")" = 644 ]
set -- $(cat "/proc/$runner/task/$runner/children")
[ "$#" = 1 ]
pid=$1
[ "$root" -ef "/proc/$pid/root" ]
kill -TERM "$runner"
check_exit direct
cmp expected direct
rm "$root/ready"

cat >containerd.toml <<'EOF'
version = 3
disabled_plugins = ["io.containerd.internal.v1.opt", "io.containerd.nri.v1.nri"]
EOF
containerd --config "$work/containerd.toml" --address "$CONTAINERD_ADDRESS" \
    --root "$work/data" --state "$work/state" --log-level warn >daemon.log 2>&1 &
daemon=$!
i=0
until [ -S "$CONTAINERD_ADDRESS" ]; do
    kill -0 "$daemon"
    i=$((i+1))
    [ "$i" -lt 200 ]
    sleep 0.05
done
ctr --timeout 5s version
# Leave both runtime-tools profiles untouched. Require terra's own diagnostic,
# not just a nonzero ctr exit (which could be a transport or parsing error).
sed 's/"gid":0/"gid":0,"umask":512/' config.json >invalid.json
if ctr --timeout 35s run --rm --config "$work/invalid.json" --runtime io.containerd.runc.v2 \
    --runc-binary="$terra" --runc-root="$work/runtime" --pid-file "$work/pid" probe \
    </dev/null >invalid.out 2>invalid.err; then
    echo 'shim accepted invalid umask' >&2
    exit 1
fi
grep -Fq 'process.user.umask must be in 0..=511' invalid.err || { cat invalid.err >&2; exit 1; }
[ ! -e pid ]
[ ! -e "$root/ready" ]
[ ! -e "$runtime_root/probe" ]

# Reuse the same ID with decimal 23 (octal 027).
sed 's/"gid":0/"gid":0,"umask":23/' config.json >valid.json
ctr --timeout 35s run --rm --config "$work/valid.json" --runtime io.containerd.runc.v2 \
    --runc-binary="$terra" --runc-root="$work/runtime" --pid-file "$work/pid" probe \
    </dev/null >shim &
runner=$!
wait_ready shim
[ "$(stat -c %a "$root/ready")" = 640 ]
pid=$(cat pid)
[ "$pid" -gt 1 ] && [ "$root" -ef "/proc/$pid/root" ] || exit 1
ctr --timeout 5s tasks list >tasks
grep -E "^probe[[:space:]]+$pid[[:space:]]+RUNNING" tasks
"$terra" --root "$runtime_root" state probe >running.json
grep -Eq '"status"[[:space:]]*:[[:space:]]*"running"' running.json
grep -Eq "\"pid\"[[:space:]]*:[[:space:]]*$pid([^0-9]|$)" running.json
ctr --timeout 5s tasks kill --signal TERM probe
check_exit shim
cmp direct shim
ctr --timeout 5s tasks list -q >tasks
ctr --timeout 5s containers list -q >containers
[ ! -s tasks ]
[ ! -s containers ]
[ ! -e "$runtime_root/probe" ]
if "$terra" --root "$runtime_root" state probe >after 2>&1; then
    echo 'runtime state still queryable after delete' >&2
    exit 1
fi
grep -Fq 'does not exist' after
echo 'standalone vs containerd/shim-runc-v2: umask, rejection, output, TERM, exit 37 and cleanup OK'
exit "$failed"
