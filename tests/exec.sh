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
printf '[launch] starting live container\n'
"$terra" run -d --name live alpha demo sh -c 'echo ready > /out/live; exec busybox sleep 2' > "$work/start"

main_pid=$(busybox cat "$cdir/live/control/ready")
main_cgroup=$(busybox cat "/proc/$main_pid/cgroup")

i=0
while [ $i -lt 20 ]; do
  [ -f "$cdir/live/layer/merged/out/live" ] && break
  busybox sleep 0.01
  i=$((i+1))
done
[ -f "$cdir/live/layer/merged/out/live" ] || { echo 'timeout waiting for live file'; exit 1; }

printf '[invalid] testing invalid settings rejection\n'
s1="$(busybox cat "$work/v1.json")"
printf ' ' >> "$work/v1.json"
rc=0; "$terra" exec live demo true 2>/dev/null || rc=$?; [ "$rc" -eq 2 ]
printf '%s' "$s1" > "$work/v1.json"
[ "$(busybox cat "$cdir/live/control/ready")" = "$main_pid" ]
[ "$(busybox cat "/proc/$main_pid/cgroup")" = "$main_cgroup" ]
[ ! -e "$cdir/live/control/extra" ]

mkregistry false true > "$registry"

printf '[exec] testing exec operations\n'
if "$terra" exec live unknownalias 2>/dev/null; then exit 1; fi

previous_mask=$(umask); umask 0002
"$terra" exec live demo sh -c '[ "$(busybox cat /input/file)" = v1 ] && [ "$(busybox cat /out/live)" = ready ] && echo execout > /out/exec_result && busybox sleep 0.18' > "$work/success"

grep -qF '"execution_role":"exec"' "$work/success"
grep -qF '"command_exit":0' "$work/success"
grep -qF '"status":"PASS"' "$work/success"

grep -qF '"environment_sha256":"'"$s1_sha"'"' "$work/success"
grep -qF '"generation":1' "$work/success"

[ "$(busybox cat "$cdir/live/layer/merged/out/exec_result")" = "execout" ]
[ ! -f "$base/v1/out/exec_result" ]

printf '[42] testing nonzero exit\n'
rc=0; "$terra" exec live demo sh -c 'busybox sleep 0.18; exit 42' > "$work/nonzero" || rc=$?; [ "$rc" -eq 42 ]
grep -qF '"command_exit":42' "$work/nonzero"

printf '[save] verifying report artifacts\n'
success_name="$(busybox grep -oE '"report_name":"run-[0-9a-f]{32}"' "$work/success" | cut -d'"' -f4)"
nonzero_name="$(busybox grep -oE '"report_name":"run-[0-9a-f]{32}"' "$work/nonzero" | cut -d'"' -f4)"
[ -n "$success_name" ]
[ -n "$nonzero_name" ]
[ "$success_name" != "$nonzero_name" ]
[ -f "$reports/$success_name/0001/result.json" ]
[ -f "$reports/$success_name/0001/execution.json" ]
[ -f "$reports/$nonzero_name/0001/result.json" ]
[ -f "$reports/$nonzero_name/0001/execution.json" ]
for n in "$success_name" "$nonzero_name"; do file=$reports/$n/0001/result.json; grep -qE '"role": *"exec"' "$file"; grep -qE '"generation": *1[,}]' "$file"; grep -qE '"changes_scope": *"shared_layer_snapshot"' "$file"; done
grep -qE '"exit": *0[,}]' "$reports/$success_name/0001/result.json"
grep -qE '"exit": *42[,}]' "$reports/$nonzero_name/0001/result.json"
[ "$(busybox cat "$cdir/live/control/ready")" = "$main_pid" ]
[ "$(busybox cat "/proc/$main_pid/cgroup")" = "$main_cgroup" ]
[ ! -e "$cdir/live/control/extra" ]

printf '[stop] stopping and removing live container\n'
"$terra" container stop live
if "$terra" exec live demo sh -c 'true' 2>/dev/null; then exit 1; fi
"$terra" container rm live

umask "$previous_mask"
echo 'exec: permissive umask checked'
printf '[check] rechecking report after container removal\n'
"$terra" check "$reports/$success_name" > "$work/checked"
busybox grep -qF 'status' "$work/checked"
(
unset TERA_ENVIRONMENTS TERA_MANAGED
echo 'exec: saved scope'
rc=0; "$terra" scenario compare --scope "$reports/$success_name" "$reports/$nonzero_name" > "$work/exec_scope" || rc=$?
[ "$rc" -eq 1 ]
grep -oE '"(coverage|comparison|status)":"[a-zA-Z_]+"' "$work/exec_scope" | head -6
for field in '"layer":"same"' '"role":"exec"' '"observation_window":"extra_execution"' '"layer_history":"carried"' '"comparison":"shared_history"' '"known_failure_after":true' '"regression":false'; do
  grep -qF "$field" "$work/exec_scope" || { echo "missing $field"; exit 1; }
done
"$terra" check --scope "$reports/$success_name" > "$work/saved_exec"
grep -qF '"coverage":"complete"' "$work/saved_exec"
"$terra" scenario compare "$reports/$success_name" "$reports/$success_name" > "$work/legacy_exec"
grep -qF '"equal":true' "$work/legacy_exec"
)
busybox grep -qF 'PASS' "$work/checked"

for d in /sys/fs/cgroup/conc-*; do
  [ -e "$d" ] && { echo "cgroup leak: $d"; exit 1; }
done
true
for kind in interrupt stop; do
printf '[exec] %s\n' "$kind"
"$terra" run -d --name live alpha demo sh -c 'exec busybox sleep 2' > "$work/start_int"
main_pid=$(busybox cat "$cdir/live/control/ready")
echo 'main created'
main_cgroup=$(cut -d: -f3 < "/proc/$main_pid/cgroup")
echo 'main group'
"$terra" exec live demo sh -c '/bin/busybox sleep 2; echo done > /out/after; exit 6' > "$work/reply" &
outer_pid=$!
echo 'spawned'
i=0
_marker_seen=0
while [ $i -lt 40 ]; do
  if [ -e "$cdir/live/control/extra/ready" ]; then
    if [ "$_marker_seen" -eq 0 ]; then
      echo 'marker seen'
      _marker_seen=1
    fi
    extra_pid=$(busybox cat "$cdir/live/control/extra/ready")
    if [ -n "$(busybox cat "/proc/$extra_pid/task/$extra_pid/children" 2>/dev/null)" ]; then
      break
    fi
  fi
  busybox sleep 0.01; i=$((i+1))
done
if [ ! -e "$cdir/live/control/extra/ready" ]; then
  rc=0; wait "$outer_pid" || rc=$?
  echo "helper not running: $rc"
  grep -oE '"(command_exit|status|complete|interrupted)":("[A-Z]+"|true|false|[0-9]+)' "$work/reply" || :
  exit 1
fi
extra_pid=$(busybox cat "$cdir/live/control/extra/ready")
[ "$extra_pid" != "$main_pid" ]
echo 'pid differs'
extra_cgroup=$(cut -d: -f3 < "/proc/$extra_pid/cgroup")
[ "$extra_cgroup" != "$main_cgroup" ]
echo 'group differs'
echo 'child alive'
extra_parent=$(dirname "$extra_cgroup")
main_parent=$(dirname "$main_cgroup")
[ "$extra_parent" = "$main_parent" ]
[ "$(busybox cat "/sys/fs/cgroup${extra_cgroup}/../cpu.max")" = "50000 100000" ]
[ "$(busybox cat "/sys/fs/cgroup${extra_cgroup}/../pids.max")" = "32" ]
[ "$(busybox cat "/sys/fs/cgroup${extra_cgroup}/../memory.max")" = "67108864" ]
children=$(busybox cat "/proc/$extra_pid/task/$extra_pid/children")
[ -n "$children" ]
echo 'limits verified'
if "$terra" exec live demo sh -c 'true' 2>/dev/null; then exit 1; fi
if [ "$kind" = interrupt ]; then
kill -TERM "$outer_pid"
else
"$terra" container stop live
fi
rc=0; wait "$outer_pid" || rc=$?
printf '[exec] helper exit %s\n' "$rc"
[ "$rc" -eq 137 ]
[ ! -e "$cdir/live/layer/merged/out/after" ]
echo 'nonzero returned'
grep -qF '"execution_role":"exec"' "$work/reply"
grep -qF '"complete":true' "$work/reply"
[ ! -e "$cdir/live/control/extra" ]
[ ! -e "/proc/$extra_pid" ]
grep -qF '"command_exit":137' "$work/reply"
for child in $children; do [ ! -e "/proc/$child" ]; done
[ ! -e "/sys/fs/cgroup${extra_cgroup}" ]
if [ "$kind" = interrupt ]; then
grep -qF '"interrupted":true' "$work/reply"
[ "$(cut -d: -f3 < "/proc/$main_pid/cgroup")" = "$main_cgroup" ]
[ "$(busybox cat "$cdir/live/control/ready")" = "$main_pid" ]
rc=0; "$terra" exec live demo true > "$work/fresh" || rc=$?; [ "$rc" -eq 0 ]
"$terra" container stop live
echo 'cleanup verified'
fi
"$terra" container rm live
[ ! -e "/sys/fs/cgroup${main_parent}" ]
done

printf '[exec] automatic stop\n'
"$terra" run -d --rm --name brief alpha demo sleep 1 > "$work/brief"
rc=0; "$terra" exec brief demo sleep 2 > "$work/ended" || rc=$?; [ "$rc" -eq 137 ]
grep -qF '"complete":true' "$work/ended"
grep -qF '"command_exit":137' "$work/ended"
i=0; while [ -e "$cdir/brief" ] && [ "$i" -lt 100 ]; do busybox sleep 0.02; i=$((i+1)); done
[ ! -e "$cdir/brief" ]
for d in /sys/fs/cgroup/conc-*; do [ ! -e "$d" ]; done

printf '[exec] helper watches main termination independent of coordinator\n'
"$terra" run --name delayed alpha demo sleep 1 > "$work/delayed" &
owner=$!
i=0; while [ ! -e "$cdir/delayed/control/ready" ] && [ "$i" -lt 40 ]; do busybox sleep .01; i=$((i+1)); done
"$terra" exec delayed demo sh -c 'busybox sleep 2; echo late > /out/late' > "$work/dreply" &
runner=$!
i=0; while [ ! -e "$cdir/delayed/control/extra/ready" ] && [ "$i" -lt 40 ]; do busybox sleep .01; i=$((i+1)); done
[ -e "$cdir/delayed/control/extra/ready" ]
kill -STOP "$owner"
rc=0; wait "$runner" || rc=$?
kill -CONT "$owner"
[ "$rc" -eq 137 ]
grep -qF '"complete":true' "$work/dreply"
wait "$owner"
[ ! -e "$cdir/delayed/layer/merged/out/late" ]
"$terra" container rm delayed > "$work/rmd"
for d in /sys/fs/cgroup/conc-*; do [ ! -e "$d" ]; done
printf '[exec] helper watches main termination independent of coordinator done\n'

printf '[exec] compare runs\n'
"$terra" run --rm --report "$reports/cmp1" alpha demo true > "$work/cmp1"
"$terra" run --rm --report "$reports/cmp2" alpha demo true > "$work/cmp2"
"$terra" scenario compare --regressions-only "$reports/cmp1" "$reports/cmp2" > "$work/cmp"

echo 'exec: before cancellation'
"$terra" run -d --name early alpha demo sleep 2 > "$work/early"

"$terra" exec early demo sleep 2 > "$work/earlyout" 2> "$work/earlyerr" &
pid=$!
kill -STOP "$pid"
kill -TERM "$pid"
kill -CONT "$pid"
rc=0; wait "$pid" || rc=$?
[ "$rc" -ne 0 ]
[ ! -e "$cdir/early/control/extra" ]
[ -d "/proc/$(cat "$cdir/early/control/ready")" ]
"$terra" exec early demo true > "$work/earlyok"
"$terra" container stop early > "$work/earlystop"
"$terra" container rm early > "$work/earlyrm"
echo 'exec: early cancellation checked'

for interrupt in caller whole; do
"$terra" run -d --name frozen alpha demo sleep 2 > "$work/frozen"
main_pid=$(cat "$cdir/frozen/control/ready")
leaf=$(cut -d: -f3 /proc/"$main_pid"/cgroup)
echo "$leaf" | grep -qE '^/conc-[0-9]+/conc-[0-9]+$'
parent=/sys/fs/cgroup$(dirname "$leaf")
[ -d "$parent" ]
echo 1 > "$parent/cgroup.freeze"
i=0; while [ $i -lt 40 ]; do
  grep -q 'frozen 1' "$parent/cgroup.events" && break
  busybox sleep .01; i=$((i+1))
done
grep -q 'frozen 1' "$parent/cgroup.events" || { echo "main not frozen"; exit 1; }
echo 'exec: frozen: container frozen'
"$terra" exec frozen demo sh -c 'echo wrong > /out/wrong' > "$work/earlyreply" 2> "$work/earlyerr" &
pid=$!
i=0; extra=''; while [ $i -lt 40 ]; do
  for f in "$parent"/conc-*/cgroup.events; do
[ "$f" != "/sys/fs/cgroup$leaf/cgroup.events" ] || continue
    dir=$(dirname "$f")
    [ "$(cat "$dir/cgroup.events" 2>/dev/null | grep -c 'populated 1')" -gt 0 ] || continue
    grep -q 'frozen 1' "$f" || continue
    extra="$dir"; break
  done
[ -n "$extra" ] && break
  busybox sleep .01; i=$((i+1))
done
[ -n "$extra" ]
[ -d "$cdir/frozen/control/extra" ]
[ ! -e "$cdir/frozen/control/extra/ready" ]
echo 'exec: frozen: pre-exec reached (interrupt='"$interrupt"')'
if [ "$interrupt" = whole ]; then
    "${terra}" container stop frozen > "$work/frozenstop"
else
    kill -TERM "$pid"
fi
rc=0; wait "$pid" || rc=$?
if [ "$interrupt" = caller ]; then
    echo 0 > "$parent/cgroup.freeze"
    [ -d "/proc/$main_pid" ]
fi
echo 'exec: frozen: rc='"$rc"
[ "$rc" -ne 0 ]
[ ! -e "$cdir/frozen/layer/merged/out/wrong" ]
[ ! -e "$extra" ]
[ ! -e "$cdir/frozen/control/extra" ]
grep -qF '"target_started":false' "$work/earlyreply"
echo 'exec: frozen: cancellation verified'
if [ "$interrupt" = caller ]; then
    "$terra" exec frozen demo true > "$work/frozenok"
    "$terra" container stop frozen > "$work/frozenstop"
fi
"$terra" container rm frozen > "$work/frozenrm"
echo 'exec: frozen: startup interruption with frozen cgroup checked (interrupt='"$interrupt"')'
done

echo 'exec: pids: hold fixture'
mksettings v2 "$reports" 1 > "$work/beta.json"
sb_sha=$(sha256of "$work/beta.json")
mkregistry false true > "$registry"
echo 'exec: pids: start limited'
"$terra" run -d --name limited beta demo sleep 2 > "$work/limited"
echo 'exec: pids: try exec'
rc=0; "$terra" exec limited demo true > "$work/limitreply" 2> "$work/limiterr" || rc=$?
[ "$rc" -eq 1 ]
grep -qF '"target_started":false' "$work/limitreply"
[ ! -e "$cdir/limited/control/extra" ]
main_pid=$(cat "$cdir/limited/control/ready")
[ -d "/proc/$main_pid" ]
"$terra" container stop limited > "$work/limitedstop"
"$terra" container rm limited > "$work/limitedrm"
for d in /sys/fs/cgroup/conc-*; do [ ! -e "$d" ]; done
echo 'exec: pids: pid-limit exec rejection checked'

# The intentionally retained layer and cgroup are reclaimed with this disposable VM.
trap - EXIT
printf '[exec] exec block cleanup\n'
"$terra" run -d --name hold alpha demo sleep 2 > "$work/hold"
"$terra" exec hold demo sleep 1 > "$work/block" 2> "$work/err" &
runner=$!
i=0; while [ ! -e "$cdir/hold/control/extra/ready" ] && [ "$i" -lt 40 ]; do busybox sleep .01; i=$((i+1)); done
pid=$(cat "$cdir/hold/control/extra/ready")
cg=$(cut -d: -f3 /proc/"$pid"/cgroup | head -1)
case "$cg" in /conc-*/conc-*) ;; *) exit 1; esac
[ -n "$cg" ]
mkdir "/sys/fs/cgroup$cg/blocker"
rc=0; wait "$runner" || rc=$?
[ "$rc" -eq 1 ]
grep -qF '"status":"ERROR"' "$work/block"
grep -qF '"recovery_required"' "$work/block"
grep -qF '"resource":"cgroup"' "$work/block"
grep -qF '"report_name":"run-' "$work/block"
grep -qF '"execution_role":"exec"' "$work/block"
grep -qx 'populated 0' "/sys/fs/cgroup$cg/blocker/cgroup.events"
[ -d "/proc/$(cat "$cdir/hold/control/ready")" ]
[ -d "$cdir/hold/control/extra" ]
[ -e "$cdir/hold" ]
rc=0; "$terra" exec hold demo true > "$work/refused" 2>&1 || rc=$?
[ "$rc" -ne 0 ]

printf '[exec] stop held container\n'
rc=0; "$terra" container stop hold > "$work/stop" 2>&1 || rc=$?
[ "$rc" -ne 0 ]
rc=0; "$terra" container status hold > "$work/held" || rc=$?; [ "$rc" -eq 1 ]
grep -qF '"status":"recovery"' "$work/held"
rc=0; "$terra" container rm hold > "$work/rm" 2>&1 || rc=$?
[ "$rc" -ne 0 ]
echo 'exec: retained recovery confirmed'
