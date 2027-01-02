#!/bin/sh
set -eu
terra=$1
busybox=$2
work=$(mktemp -d)
trap 'if [ $? = 0 ]; then rm -rf "$work"; else echo "environment diagnostics: $work" >&2; fi' EXIT
base=$work/base
reports=$work/reports
mkdir -m 700 "$reports"
echo '+cpu +memory +pids' > /sys/fs/cgroup/cgroup.subtree_control

mkbase() {
    mkdir -p "$base/$1/proc" "$base/$1/bin" "$base/$1/input" "$base/$1/out"
    cp "$busybox" "$base/$1/bin/busybox"
    echo "$1" > "$base/$1/input/file"
}
mkbase v1
mkbase v2

sha256of() { sha256sum "$1" | cut -c1-64; }

bb_sha=$(sha256of "$base/v1/bin/busybox")
mksettings() {
    _ver=$1; _rpt=$2; _pids=$3
    _fsha=$(sha256of "$base/$_ver/input/file")
    printf '{"format_version":1,"base":"%s","reports":"%s","programs":{"demo":"/bin/busybox"},"config":{"timeout_ms":3000,"limits":{"memory_bytes":67108864,"pids":%s,"cpu_quota_us":50000},"access":{"read":["/input"],"write":["/out"],"execute":["/bin"]}},"network":{"external":false,"loopback":false},"pins":[{"path":"/bin/busybox","sha256":"%s"},{"path":"/input/file","sha256":"%s"}]}' \
        "$base/$_ver" "$_rpt" "$_pids" "$bb_sha" "$_fsha"
}

s1=$(mksettings v1 "$reports" 32)
s2=$(mksettings v2 "$reports" 32)
sb=$(mksettings v2 "$reports" 32)

printf '%s' "$s1" > "$work/v1.json"; chmod 600 "$work/v1.json"
printf '%s' "$s2" > "$work/v2.json"; chmod 600 "$work/v2.json"
printf '%s' "$sb" > "$work/beta.json"; chmod 600 "$work/beta.json"

s1_sha=$(sha256of "$work/v1.json")
s2_sha=$(sha256of "$work/v2.json")
sb_sha=$(sha256of "$work/beta.json")

mkregistry() {
    _a1cur=$1; _a2cur=$2
    printf '{"format_version":1,"ceilings":{"cpu_quota_us":50000,"memory_bytes":67108864,"pids":32,"timeout_ms":5000,"scratch_bytes":1048576},"environments":[{"name":"alpha","current":%s,"path":"%s","sha256":"%s"},{"name":"alpha","current":%s,"path":"%s","sha256":"%s"},{"name":"beta","current":true,"path":"%s","sha256":"%s"}]}' \
        "$_a1cur" "$work/v1.json" "$s1_sha" \
        "$_a2cur" "$work/v2.json" "$s2_sha" \
        "$work/beta.json" "$sb_sha"
}

registry=$work/registry.json
mkregistry true false > "$registry"
export TERA_ENVIRONMENTS=$registry

cdir="${TERA_ENVIRONMENTS}.containers"
"$terra" container create --name svc1 alpha demo sh -c 'echo x >> /out/state; exec busybox sleep 2'

state="$cdir/svc1/layer/merged/out/state"
status_out=$("$terra" container status svc1)
echo "$status_out" | grep -q '"status":"created"'

prev_pid=""
for g in 1 2; do
    "$terra" container start svc1 > "$work/status"
    i=0
    while [ $i -lt 30 ]; do
        count=$(wc -l < "$state" 2>/dev/null || echo 0)
        [ "$count" -ge "$g" ] && break
        busybox sleep 0.02
        i=$((i+1))
    done
    count=$(wc -l < "$state")
    [ "$count" -eq "$g" ]

    status_out=$("$terra" container status svc1)
    echo "$status_out" | grep -q '"status":"running"'
    echo "$status_out" | grep -q "\"generation\":$g"

    pid=$(cat "$cdir/svc1/control/ready")
    [ -d "/proc/$pid" ]

    if [ "$g" -eq 2 ]; then
        [ "$pid" != "$prev_pid" ]
    fi
    prev_pid="$pid"

    if "$terra" container rm svc1 > "$work/status" 2>&1; then exit 1; fi
    if "$terra" container start svc1 > "$work/status" 2>&1; then exit 1; fi

    "$terra" container stop svc1 > "$work/status"
    "$terra" container status svc1 | grep -q '"status":"stopped"'
    grep -oE 'run-[0-9a-f]{32}' "$cdir/svc1/state.json" | head -1 > "$work/gen$g"
    [ -s "$work/gen$g" ]
    [ ! -d "/proc/$pid" ]
done

touch "$cdir/svc1/layer/unowned"
if "$terra" container rm svc1 > "$work/status" 2>&1; then exit 1; fi
[ -f "$cdir/svc1/layer/unowned" ]
rm "$cdir/svc1/layer/unowned"
"$terra" container rm svc1 > "$work/status"
(
unset TERA_ENVIRONMENTS TERA_MANAGED
echo 'container: saved generations'
before=$reports/$(cat "$work/gen1")
after=$reports/$(cat "$work/gen2")
[ "$before" != "$after" ]
[ -f "$before/run-end.json" ]
[ -f "$after/run-end.json" ]
rc=0; "$terra" scenario compare --scope "$before" "$after" > "$work/carry" || rc=$?
[ "$rc" -eq 1 ]
for field in '"layer":"same"' '"generation":1' '"generation":2' '"layer_history":"carried"' '"observation_window":"main_execution"' '"comparable":false' '"regression":false'; do
  grep -qF "$field" "$work/carry" || { echo "missing $field"; exit 1; }
done
)
echo "ALL OK"

"$terra" run --name kept --report "$reports/kept" alpha demo sh -c 'echo data > /out/kept' > "$work/result"
test "$(cat "$cdir/kept/layer/merged/out/kept")" = "data"
test ! -e "$base/v1/out/kept"
rc=0; "$terra" run --name kept alpha demo true > "$work/result2" 2>&1 || rc=$?; test "$rc" != 0
"$terra" container rm kept > "$work/result3"
test ! -e "$cdir/kept"
test -s "$reports/kept/summary.json"
test -s "$reports/kept/0001/execution.json"
"$terra" check "$reports/kept" > "$work/check"
grep -q '"status":"PASS"' "$work/check"
"$terra" run --name once --rm alpha demo true > "$work/result4"
test ! -e "$cdir/once"
rc=0; "$terra" run --rm --name failed alpha demo sh -c 'echo crash > /out/save; exit 42' > "$work/result5" 2>&1 || rc=$?; test "$rc" = 1
test "$(cat "$cdir/failed/layer/merged/out/save")" = crash
"$terra" container rm failed > "$work/result6"
test -z "$(find /sys/fs/cgroup -maxdepth 1 -name 'conc-*' 2>/dev/null)"
printf '[case1] detached container lifecycle\n'
mkregistry true false > "$registry"
"$terra" run -d --name detached alpha demo sh -c 'echo yes > /out/up; exec busybox sleep 2' > "$work/case1.out" 2>&1
status_out=$("$terra" container status detached 2>&1)
printf '%s' "$status_out" | grep -qF '"status":"running"'
"$terra" container stop detached > "$work/case1stop.out" 2>&1
status_out2=$("$terra" container status detached 2>&1)
printf '%s' "$status_out2" | grep -qF '"status":"stopped"'
"$terra" container rm detached > "$work/case1rm.out" 2>&1
if grep -Fq "$cdir/" /proc/self/mountinfo; then exit 1; fi
test -z "$(find /sys/fs/cgroup -maxdepth 1 -name 'conc-*' 2>/dev/null)"
printf 'PASS case1\n'
stopped() {
    _i=0
    while [ "$_i" -lt 100 ]; do
"$terra" container status "$1" > "$work/poll" || { grep -q '"status":"recovery"' "$work/poll" && echo 'container: recovery detected'; return 1; }
        grep -qF '"status":"stopped"' "$work/poll" && return 0
        sleep 0.02
        _i=$(( _i + 1 ))
    done
    return 1
}
printf '[case0] umask detached quick containers\n'
( umask 0002
for i in 1 2 3; do
  "$terra" run -d --name "fast$i" alpha demo true > "$work/fast$i.out" 2>&1
echo 'container: fast started'
stopped "fast$i"
echo 'container: fast stopped'
  "$terra" container rm "fast$i" > "$work/fast$i.rm" 2>&1
echo 'container: fast removed'
done
for i in 1 2 3; do
  "$terra" run --rm -d --name "once$i" alpha demo true > "$work/once$i.out" 2>&1
echo 'container: once started'
  c=0; until [ ! -e "$cdir/once$i" ] || [ "$c" -ge 100 ]; do sleep .02; c=$((c+1)); done
  test ! -e "$cdir/once$i"
echo 'container: once deleted'
done
"$terra" container create --name short alpha demo true > "$work/short.out" 2>&1
echo 'container: short created'
"$terra" container start short > "$work/short.start" 2>&1
stopped short
"$terra" container rm short > "$work/short.rm" 2>&1
echo 'container: short removed'
"$terra" run -d --name perm alpha demo sleep 2 > "$work/perm.out" 2>&1
echo 'container: perm started'
"$terra" container stop perm > "$work/perm.stop" 2>&1
"$terra" container rm perm > "$work/perm.rm" 2>&1
)
printf '[case0b] overlay comma path rollback\n'
nocomma_env="$work/no,overlay"
cp "$TERA_ENVIRONMENTS" "$nocomma_env"
rc=0; TERA_ENVIRONMENTS="$nocomma_env" "$terra" run --name retry alpha demo true > "$work/badrun.out" 2>&1 || rc=$?
test "$rc" != 0
test ! -e "$nocomma_env.containers/retry"
for n in 1 2 3 4 5 6 7 8; do "$terra" container status racer > /dev/null 2>&1 || :; done &
reader_pid=$!
create_rc=0
"$terra" container create --name racer alpha demo true > /dev/null 2>&1 || create_rc=$?
wait "$reader_pid"
if [ "$create_rc" -eq 0 ]; then
  "$terra" container rm racer > /dev/null 2>&1
fi
test ! -e "$cdir/racer"
"$terra" container create --name racer alpha demo true > /dev/null 2>&1
"$terra" container rm racer > /dev/null 2>&1
# fork rollback test
cg=/sys/fs/cgroup/terra-fork-$$
mkdir "$cg"
echo 1 > "$cg/pids.max"
"$terra" run --name forkcase alpha demo true > "$work/forkcase" 2>&1
before=$(sha256sum "$cdir/forkcase/state.json" | cut -d' ' -f1)
rc=0; sh -c 'echo $$ > "$1/cgroup.procs" || exit 99; exec "$2" container start forkcase' sh "$cg" "$terra" > "$work/forkcase_start" 2>&1 || rc=$?
[ "$rc" -ne 0 ] || { echo "FAIL: expected nonzero rc"; exit 1; }
[ "$rc" -ne 99 ] || { echo "FAIL: cgroup join failed"; exit 1; }
grep -q 'max [1-9]' "$cg/pids.events" || { echo "FAIL: no pids.events max hit"; exit 1; }
after=$(sha256sum "$cdir/forkcase/state.json" | cut -d' ' -f1)
[ "$before" = "$after" ] || { echo "FAIL: state.json changed after fork failure"; exit 1; }
rmdir "$cg"
"$terra" container rm forkcase > /dev/null 2>&1
echo 'container: fork rollback OK'
printf 'invalid\n' > "$base/v2/bin/busybox"
chmod 755 "$base/v2/bin/busybox"
bad=$(sha256of "$base/v2/bin/busybox")
sed "s/$bb_sha/$bad/g" "$work/v2.json" > "$work/beta.json"
sb_sha=$(sha256of "$work/beta.json")
mkregistry true false > "$registry"
trap - EXIT
rc=0
"$terra" run --rm --name badexec beta demo > "$work/result" 2>&1 || rc=$?
test "$rc" = 1
test -d "$cdir/badexec/layer"
rc=0
"$terra" container status badexec > "$work/status" 2>&1 || rc=$?
test "$rc" = 1
grep -q '"status":"recovery"' "$work/status"
if "$terra" container rm badexec > /dev/null 2>&1; then exit 1; fi
test -d "$cdir/badexec/layer"
echo 'container: startup failure retained'
echo 'container: OK'
