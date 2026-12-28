#!/bin/sh
# Root in a disposable Linux guest, with a statically linked BusyBox.
set -eu
conc=${1:-/tera}
busybox=${2:-/bin/busybox}
work=$(mktemp -d)
bundle=$work/bundle
root=$bundle/rootfs
oci() { "$conc" --root "$work/state" --log "$work/log" --log-format json "$@"; }
cleanup() {
    oci delete --force probe 2>/dev/null || :
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
reject() {
    if oci "$@" >"$work/unexpected" 2>"$work/error"; then
        echo "unexpected success: $*" >&2
        exit 1
    fi
    [ -s "$work/error" ]
}
wait_state() {
    i=0
    until oci state probe | grep -Fq "\"status\":\"$1\""; do
        i=$((i+1))
        [ "$i" -lt 100 ] || { echo "timeout waiting for $1" >&2; exit 1; }
        sleep 0.05
    done
}
mkdir -p "$root/bin" "$root/proc" "$root/work"
cp "$busybox" "$root/bin/busybox"
ln -s busybox "$root/bin/sh"
cat >"$root/probe" <<'EOF'
set -eu
[ "$$" = 1 ]
[ "$PWD" = /work ]
[ "$1" = 'two words' ]
[ "$FROM_SPEC" = 'a=b' ]
[ -z "${HOST_ONLY:-}" ]
[ "$(busybox hostname)" = oci-test ]
busybox grep -Eq '^NoNewPrivs:[[:space:]]*1$' /proc/1/status
trap 'echo stopped; exit 37' TERM
echo started
: > ready
i=0
while [ "$i" -lt 100 ]; do
    busybox sleep 0.2
    i=$((i+1))
done
exit 99
EOF
cat >"$work/good" <<'EOF'
{
  "ociVersion":"1.0.2", "root":{"path":"rootfs"}, "hostname":"oci-test",
  "annotations":{"example.org/test":"value"},
  "process":{"user":{"uid":0,"gid":0}, "cwd":"/work", "noNewPrivileges":true,
             "args":["/bin/sh","/probe","two words"], "env":["PATH=/bin","FROM_SPEC=a=b"]},
  "mounts":[{"destination":"/proc","type":"proc","source":"proc","options":["nosuid","nodev","noexec"]}],
  "linux":{"namespaces":[{"type":"pid"},{"type":"ipc"},{"type":"uts"},{"type":"mount"}]}
}
EOF
config=$bundle/config.json
export HOST_ONLY=secret
oci -v | grep -q 'tera version'
oci features | grep -q 'ociVersionMin'
reject state missing
reject delete ../outside
reject create --bundle "$bundle" --no-pivot probe
for change in 's/"path":"rootfs"/"path":"rootfs","readonly":true/' \
    's/"user":/"capabilities":{},"user":/' 's/"user":/"terminal":true,"user":/' \
    's/"linux":{/"linux":{"seccomp":{},/' 's/"linux":{/"linux":{"resources":{},/' \
    's/"type":"ipc"/"type":"network"/' 's|"/work"|"/absent"|'; do
    sed "$change" "$work/good" >"$config"
    reject create -b "$bundle" --pid-file "$work/pid" probe
    [ ! -e "$work/pid" ]
    [ ! -e "$work/state/probe" ]
done
grep -q '"level":"error"' "$work/log"
cp "$work/good" "$config"
reject create -b "$bundle" --pid-file "$work/missing/pid" probe
[ ! -e "$work/state/probe" ]
oci create --bundle "$bundle" --pid-file "$work/pid" probe </dev/null >"$work/out"
pid=$(cat "$work/pid")
[ "$pid" -gt 1 ]
[ "$root" -ef "/proc/$pid/root" ]
oci state probe >"$work/created"
for field in '"id":"probe"' '"status":"created"' "\"pid\":$pid," "\"bundle\":\"$bundle\"" '"example.org/test":"value"'; do
    grep -Fq "$field" "$work/created"
done
reject create -b "$bundle" probe
[ ! -e "$root/work/ready" ]
[ ! -s "$work/out" ]
# The running process must use the configuration captured at create time.
echo '{}' >"$config"
oci start probe
wait_state running
reject start probe
reject delete probe
reject kill --all probe TERM
i=0
while [ ! -f "$root/work/ready" ]; do
    i=$((i+1))
    [ "$i" -lt 100 ] || exit 1
    sleep 0.05
done
oci kill probe SIGTERM
wait_state stopped
printf 'started\nstopped\n' >"$work/expected"
cmp "$work/expected" "$work/out"
reject kill probe 9
reject start probe
oci delete probe
reject state probe
[ ! -e "$work/state/probe" ]
[ ! -e "$root/proc/1" ]

# A failed exec must not be reported as a successful start.
sed 's|/bin/sh|/missing|' "$work/good" >"$config"
oci create -b "$bundle" probe </dev/null >"$work/out" 2>"$work/exec-error"
reject start probe
wait_state stopped
oci delete probe
cp "$work/good" "$config"
rm "$root/work/ready"
oci create -b "$bundle" probe
oci kill --all probe 9
wait_state stopped
oci delete probe
oci create -b "$bundle" probe
oci delete -f probe
[ ! -e "$root/work/ready" ]
reject state probe
echo 'OCI create, start, state, kill, delete and rejection checks: OK'
