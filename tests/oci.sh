#!/bin/sh
# Root in a disposable Linux guest, with a statically linked BusyBox.
set -eu
terra=${1:-/terra}
busybox=${2:-/bin/busybox}
work=$(mktemp -d)
bundle=$work/bundle
root=$bundle/rootfs
cg=/sys/fs/cgroup
limited=$cg/oci-fixture-$$
restore_controllers=
blocker=
owns_group=false
oci() { "$terra" --root "$work/state" --log "$work/log" --log-format json "$@"; }
cleanup() {
    if [ -n "$blocker" ]; then rmdir "$blocker" || :; fi
    if [ -f "$work/state/probe/unrelated" ]; then mv "$work/state/probe/unrelated" "$work/unrelated"; fi
    oci delete --force probe 2>/dev/null || :
    if $owns_group; then rmdir "$limited"; fi
    if [ -n "$restore_controllers" ]; then echo "$restore_controllers" >"$cg/cgroup.subtree_control"; fi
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
while [ ! -e release ]; do busybox sleep 0.05; done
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
oci -v | grep -q 'terra version'
oci features | grep -q 'ociVersionMin'
reject state missing
reject delete ../outside
reject create --bundle "$bundle" --no-pivot probe
for change in 's/"path":"rootfs"/"path":"rootfs","readonly":true/' \
    's/"user":/"capabilities":{},"user":/' 's/"user":/"terminal":true,"user":/' \
    's/"gid":0/"gid":0,"umask":512/' 's/"gid":0/"gid":0,"umask":-1/' \
    's/"gid":0/"gid":0,"umask":null/' 's/"gid":0/"gid":0,"umask":"027"/' \
    's/"gid":0/"gid":0,"umask":1.5/' 's/"gid":0/"gid":0,"umask":0,"umask":1/' \
    's/"linux":{/"linux":{"seccomp":{},/' 's/"linux":{/"linux":{"resources":{},/' \
    's/"type":"ipc"/"type":"network"/' 's|"/work"|"/absent"|'; do
    sed "$change" "$work/good" >"$config"
    reject create -b "$bundle" --pid-file "$work/pid" probe
    [ ! -e "$work/pid" ]
    [ ! -e "$work/state/probe" ]
done
grep -q '"level":"error"' "$work/log"
grep -q 'OCI init setup failed: process.cwd:' "$work/log"
cp "$work/good" "$config"
reject create -b "$bundle" --pid-file "$work/missing/pid" probe
[ ! -e "$work/state/probe" ]
oci create --bundle "$bundle" --pid-file "$work/pid" probe </dev/null >"$work/out"
pid=$(cat "$work/pid")
[ "$pid" -gt 1 ]
[ "$root" -ef "/proc/$pid/root" ]
[ "$(readlink "/proc/$pid/ns/net")" = "$(readlink /proc/self/ns/net)" ]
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
# Running describes the OCI lifecycle, not application readiness.
[ ! -e "$root/work/ready" ]
oci kill probe STOP
i=0
until grep -Eq '^State:[[:space:]]*T' "/proc/$pid/status"; do
    i=$((i+1))
    [ "$i" -lt 100 ] || exit 1
    sleep 0.05
done
wait_state running
: > "$root/work/release"
oci kill probe CONT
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
grep -q '"msg":"execve:' "$work/log"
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

# Keep create's inherited mask fixed; start must not replace it or the spec.
cat >"$root/mask" <<'EOF'
set -e
: > file
busybox mkdir dir
EOF
check_mask() {
    sed -e 's|/probe|/mask|' -e "s/\"gid\":0/\"gid\":0$1/" "$work/good" >"$config"
    (umask 027; oci create -b "$bundle" probe)
    (umask 077; oci start probe)
    wait_state stopped
    oci delete probe
    [ "$(stat -c %a "$root/work/file")" = "$2" ]
    [ "$(stat -c %a "$root/work/dir")" = "$3" ]
    rm "$root/work/file"
    rmdir "$root/work/dir"
}
check_mask '' 640 750
check_mask ',"umask":0' 666 777
check_mask ',"umask":63' 600 700
check_mask ',"umask":511' 0 0
echo 'OCI inherited and explicit process.user.umask: OK'

# Observe the kernel state after exec, not just the JSON accepted by create.
cat >"$work/restricted" <<'EOF_CONFIG'
{
  "ociVersion":"1.3.0", "root":{"path":"rootfs"},
  "process":{"user":{"uid":0,"gid":0},"cwd":"/work","args":["sh","/inspect"],
    "env":["PATH=/absent:/bin"],"rlimits":[
      {"type":"RLIMIT_FSIZE","soft":32768,"hard":65536},
      {"type":"RLIMIT_CORE","soft":0,"hard":0},
      {"type":"RLIMIT_MEMLOCK","soft":4096,"hard":8192},
      {"type":"RLIMIT_NOFILE","soft":123,"hard":456}],
    "capabilities":{"bounding":["CAP_CHOWN","CAP_KILL"],"effective":["CAP_KILL","CAP_CHOWN"],
      "permitted":["CAP_CHOWN","CAP_KILL"],"inheritable":["CAP_KILL"],"ambient":["CAP_KILL"]}},
  "mounts":[
    {"destination":"/dev","type":"tmpfs","source":"tmpfs","options":["nosuid","strictatime","mode=755","size=65536k"]},
    {"destination":"/dev/pts","type":"devpts","source":"devpts","options":["nosuid","noexec","newinstance","ptmxmode=0666","mode=0620","gid=5"]},
    {"destination":"/dev/shm","type":"tmpfs","source":"shm","options":["nosuid","noexec","nodev","mode=1777","size=65536k"]},
    {"destination":"/dev/mqueue","type":"mqueue","source":"mqueue","options":["nosuid","noexec","nodev"]},
    {"destination":"/sys","type":"sysfs","source":"sysfs","options":["nosuid","noexec","nodev","ro"]}],
  "linux":{
    "resources":{"devices":[{"allow":false,"access":"rwm"}]},
    "namespaces":[{"type":"pid"},{"type":"mount"},{"type":"network"},{"type":"ipc"},{"type":"uts"}]}
}
EOF_CONFIG
cat >"$root/inspect" <<'EOF_PROBE'
set -eu
read -r actual </proc/1/cgroup
read -r expected <expected-group
[ "$actual" = "$expected" ]
[ "$(ulimit -Sn)" = 123 ] && [ "$(ulimit -Hn)" = 456 ] || exit 1
busybox grep -Eq '^Max file size[[:space:]]+32768[[:space:]]+65536[[:space:]]+bytes' /proc/1/limits
busybox grep -Eq '^Max core file size[[:space:]]+0[[:space:]]+0[[:space:]]+bytes' /proc/1/limits
busybox grep -Eq '^Max locked memory[[:space:]]+4096[[:space:]]+8192[[:space:]]+bytes' /proc/1/limits
[ -c /dev/null ] && [ -c /dev/ptmx ] || exit 1
busybox grep -E '^Cap(Inh|Prm|Eff|Bnd|Amb):' /proc/1/status
busybox grep -E ' /sys sysfs ro,' /proc/mounts
read -r flags </sys/class/net/lo/flags
[ "$((flags & 1))" = 0 ]
busybox grep -E ' /dev/shm tmpfs ' /proc/mounts
busybox grep -E ' /dev/mqueue mqueue ' /proc/mounts
if busybox cat /dev/null; then echo 'device allowed'; else echo 'device denied'; fi
# The kernel must stop the copy at the soft file-size limit.
exec busybox cat /bin/busybox >capped
EOF_PROBE
no_group() {
    for group in "$cg"/conc-oci-* "$limited"/conc-oci-*; do [ ! -e "$group" ] || exit 1; done
}
refuse_policy() {
    reject create -b "$bundle" --pid-file "$work/new-pid" probe
    [ ! -e "$work/new-pid" ]
    [ ! -e "$work/state/probe" ]
    no_group
    echo "OCI rejected $1"
}
cp "$work/restricted" "$config"
ln -s work "$root/dev"
refuse_policy 'symlink mount target'
rm "$root/dev"
for change in 's/CAP_CHOWN/CAP_UNKNOWN/g' 's/CAP_KILL/CAP_SYS_ADMIN/g' \
    's/"ambient":\["CAP_KILL"\]/"ambient":["CAP_CHOWN"]/' \
    's/"effective":\["CAP_KILL","CAP_CHOWN"\]/"effective":[]/' \
    's/"allow":false/"allow":true/' 's/"hard":456/"hard":12/' 's/"soft":123/"soft":3/' \
    's/RLIMIT_MEMLOCK/RLIMIT_FSIZE/' 's/RLIMIT_MEMLOCK/RLIMIT_UNKNOWN/' \
    's/"hard":65536/"hard":16384/' 's/"soft":32768/"soft":-1/' \
    's/"RLIMIT_CORE"/{"RLIMIT_CORE":null}/' \
    's/"nodev","ro"/"nodev","rw"/' 's/"network"/"network","path":"\/proc\/1\/ns\/net"/'; do
    sed "$change" "$work/restricted" >"$config"
    refuse_policy "$change"
done
# Even a privileged init may not raise inherited descriptor or byte limits.
(
    cp "$work/restricted" "$config"
    ulimit -Sn 100
    refuse_policy 'raise soft descriptor limit'
    ulimit -Sn 123
    ulimit -Hn 400
    refuse_policy 'raise hard descriptor limit'
)
(
    ulimit -Sc 0
    sed '/RLIMIT_CORE/s/"soft":0,"hard":0/"soft":1,"hard":1/' "$work/restricted" >"$config"
    refuse_policy 'raise soft core limit'
    ulimit -c 0
    sed '/RLIMIT_CORE/s/"hard":0/"hard":1/' "$work/restricted" >"$config"
    refuse_policy 'raise hard core limit'
)
# Run create alone under a finite inherited ceiling. Later lifecycle commands
# deliberately run from the original group, including deletion and retry.
for controller in pids memory; do
    if ! grep -qw "$controller" "$cg/cgroup.subtree_control"; then
        restore_controllers="$restore_controllers -$controller"
    fi
done
echo '+pids +memory' >"$cg/cgroup.subtree_control"
mkdir "$limited"
owns_group=true
echo 16 >"$limited/pids.max"
echo 134217728 >"$limited/memory.max"
wait_empty() {
    i=0
    until [ "$(cat "$limited/pids.current")" = 0 ]; do
        i=$((i+1))
        [ "$i" -lt 100 ] || exit 1
        sleep 0.05
    done
}
limited_create() {
    sh -ec 'echo $$ >"$1/cgroup.procs"; shift; exec "$@"' sh "$limited" \
        "$terra" --root "$work/state" --log "$work/log" --log-format json \
        create -b "$bundle" --pid-file "$1" probe
}
cp "$work/restricted" "$config"
echo 0 >"$limited/cgroup.max.depth"
if limited_create "$work/new-pid" 2>"$work/error"; then exit 1; fi
[ ! -e "$work/new-pid" ]
[ ! -e "$work/state/probe" ]
no_group
echo max >"$limited/cgroup.max.depth"
if limited_create "$work/missing/pid" 2>"$work/error"; then exit 1; fi
[ ! -e "$work/state/probe" ]
no_group
# Hold a fixture-owned child directory so cleanup must preserve its recovery
# record. Forced deletion must not remove unrelated files or unmarked IDs.
limited_create "$work/retry-pid"
for group in "$limited"/conc-oci-*; do
    mkdir "$group/fixture"
    blocker=$group/fixture
done
reject delete --force probe
[ -d "$blocker" ]
[ -s "$work/state/probe/conc.json" ]
[ -s "$work/state/probe/devices" ]
wait_state stopped
rmdir "$blocker"
blocker=
: >"$work/state/probe/unrelated"
reject delete --force probe
[ -f "$work/state/probe/unrelated" ]
mv "$work/state/probe/unrelated" "$work/unrelated"
oci delete --force probe
[ ! -e "$work/state/probe" ]
wait_empty
no_group
mkdir "$work/state/unmarked"
: >"$work/state/unmarked/keep"
reject delete --force unmarked
[ -f "$work/state/unmarked/keep" ]
for access in allowed denied; do
    if [ "$access" = allowed ]; then sed '/"resources":/d' "$work/restricted" >"$config"
    else cp "$work/restricted" "$config"; fi
    limited_create "$work/new-pid" >"$work/inspect" 2>"$work/device-error"
    pid=$(cat "$work/new-pid")
    [ "$(cat "$limited/pids.max")" = 16 ]
    [ "$(cat "$limited/pids.current")" = 1 ]
    max=$(cat "$limited/memory.max")
    current=$(cat "$limited/memory.current")
    [ "$max" = 134217728 ]
    [ "$current" -gt 0 ] && [ "$current" -le "$max" ] || exit 1
    if [ "$access" = denied ]; then
        grep -qx "$pid" "$limited"/conc-oci-*/cgroup.procs
    else
        grep -qx "$pid" "$limited/cgroup.procs"
    fi
    cat "/proc/$pid/cgroup" >"$root/work/expected-group"
    net=$(readlink "/proc/$pid/ns/net")
    host_net=$(readlink /proc/self/ns/net)
    [ "$net" != "$host_net" ]
    oci start probe
    wait_state stopped
    oci delete probe
    rm "$work/new-pid"
    wait_empty
    no_group
    [ "$("$busybox" wc -c <"$root/work/capped")" -eq 32768 ]
    rm "$root/work/capped"
    cat "$work/inspect"
    for cap in Prm Eff Bnd; do grep -Eq "^Cap$cap:[[:space:]]*0+21$" "$work/inspect"; done
    for cap in Inh Amb; do grep -Eq "^Cap$cap:[[:space:]]*0+20$" "$work/inspect"; done
    grep -qx "device $access" "$work/inspect"
    if [ "$access" = denied ]; then grep 'Operation not permitted' "$work/device-error"; fi
done
# sh exists in /bin; a missing PATH entry must not fall back to it.
sed 's|PATH=/absent:/bin|PATH=/absent|' "$work/restricted" >"$config"
oci create -b "$bundle" probe 2>"$work/exec-error"
reject start probe
grep 'execve:' "$work/error"
wait_state stopped
oci delete probe
no_group
echo 'OCI post-exec capabilities, rlimits, PATH, network, mounts, device filter and rollback: OK'

# Same executable and writable directory. Vary only the masked comparison for
# mkdirat(dirfd, path, mode); BusyBox requests 0777 before umask.
cat >"$work/filter" <<'EOF_FILTER'
{
  "ociVersion":"1.3.0", "root":{"path":"rootfs"},
  "process":{"user":{"uid":0,"gid":0,"umask":23},"cwd":"/work","args":["busybox","mkdir","created"],
    "env":["PATH=/bin"],"capabilities":{"bounding":[]}},
  "linux":{"namespaces":[{"type":"pid"},{"type":"mount"},{"type":"ipc"},{"type":"uts"}],
    "seccomp":{"defaultAction":"SCMP_ACT_ERRNO","architectures":["SCMP_ARCH_AARCH64"],"syscalls":[
      {"action":"SCMP_ACT_ALLOW","names":["prctl","capset","accept4","read","write","recvfrom","sendto","close","execve","exit_group","set_tid_address","rt_sigaction","rt_sigprocmask","getuid","geteuid","getgid","getegid","getpid","getppid","brk","mmap","mprotect","munmap","ioctl","writev","fcntl","getrandom","fstat","newfstatat","exit"]},
      {"action":"SCMP_ACT_ALLOW","names":["mkdirat"],"args":[{"index":2,"op":"SCMP_CMP_MASKED_EQ","value":511,"valueTwo":511}]}
    ]}}
}
EOF_FILTER
for change in 's/SCMP_CMP_MASKED_EQ/SCMP_CMP_NE/' 's/mkdirat/not_a_syscall/' 's/SCMP_ARCH_AARCH64/SCMP_ARCH_X86/' 's/SCMP_ACT_ERRNO/SCMP_ACT_ALLOW/'; do
    sed "$change" "$work/filter" >"$config"
    refuse_policy "$change"
done
for mode in 511 0; do
    sed "s/\"valueTwo\":511/\"valueTwo\":$mode/" "$work/filter" >"$config"
    oci create -b "$bundle" probe 2>"$work/seccomp-error"
    oci start probe
    wait_state stopped
    oci delete probe
    if [ "$mode" = 511 ]; then
        [ "$(stat -c %a "$root/work/created")" = 750 ]
        rmdir "$root/work/created"
    else
        [ ! -e "$root/work/created" ]
        grep 'Operation not permitted' "$work/seccomp-error"
    fi
done
echo 'OCI seccomp argument match/mismatch and unsupported policy rejection: OK'
