#!/bin/sh
# Disposable offline guest only. Never print target output or private evidence.
set -eu
[ "$1" = /terra ] && [ -r /stage ] && [ -x /darkhttpd ] && [ -x /ld-musl-aarch64.so.1 ] || exit 1
umask 077
grep -q ' /tmp tmpfs ' /proc/mounts
for dev in /sys/class/net/*; do [ ! -e "$dev/device" ]; done
[ -z "$(ip route)" ] && [ -z "$(ip -6 route | grep -v ' dev lo ')" ] || exit 1
terra=$1
work=$(mktemp -d)
exec 2> "$work/err"
base=$work/base
reports=$work/reports
mkdir -m 700 "$reports"
mkdir -p "$base/bin" "$base/lib" "$base/proc" "$base/input" "$base/out"
cp /darkhttpd "$base/bin/"
cp /ld-musl-aarch64.so.1 "$base/lib/"
chmod 555 "$base/bin/darkhttpd" "$base/lib/ld-musl-aarch64.so.1"
printf 'resident-private-body\n' > "$base/input/probe.txt"
chmod 444 "$base/input/probe.txt"
digest=$(sha256sum "$base/input/probe.txt" | cut -d ' ' -f1)
wrong=$(printf 'wrong\n' | sha256sum | cut -d ' ' -f1)
echo '+cpu +memory +pids' > /sys/fs/cgroup/cgroup.subtree_control
clean() {
    [ -z "$(find /sys/fs/cgroup -type d -name 'conc-*')" ]
    [ -z "$(find "$work" -name .branch)" ]
    if grep -Fq "$work/" /proc/self/mountinfo; then exit 1; fi
    if grep -xq darkhttpd /proc/[0-9]*/comm 2>/dev/null; then exit 1; fi
}
private() {
    if grep -Eiq 'resident-private-body|GET /|HTTP/1|Connection:|Content-Length:|Content-Type:|Server:' "$@"; then exit 1; fi
}
cp "$2" "$base/bin/busybox"
chmod 555 "$base/bin/busybox"
sha() { sha256sum "$1" | cut -c1-64; }
settings_path=$work/settings
cat > "$settings_path" <<JSON
{"format_version":1,"base":"$base","reports":"$reports",
 "network":{"external":false,"loopback":true},
 "config":{"access":{"read":["/input"],"write":["/out"],"execute":["/bin","/lib"],"listen":18082},"exchange":{"path":"/probe.txt","response_sha256":"$digest"},
  "timeout_ms":7000,"limits":{"pids":24,"cpu_quota_us":50000,"memory_bytes":67108864}},
 "programs":{"web":"/bin/darkhttpd","demo":"/bin/busybox"},
 "pins":[
   {"path":"/input/probe.txt","sha256":"$(sha "$base/input/probe.txt")"},
   {"path":"/bin/busybox","sha256":"$(sha "$base/bin/busybox")"},
   {"path":"/bin/darkhttpd","sha256":"$(sha "$base/bin/darkhttpd")"},
   {"path":"/lib/ld-musl-aarch64.so.1","sha256":"$(sha "$base/lib/ld-musl-aarch64.so.1")"}
 ]}
JSON
chmod 600 "$settings_path"
export TERA_ENVIRONMENTS=$work/registry
settings_sha=$(sha "$settings_path")
cat > "$TERA_ENVIRONMENTS" <<JSON
{"format_version":1,
 "ceilings":{"cpu_quota_us":50000,"memory_bytes":67108864,"pids":24,"timeout_ms":9000,"scratch_bytes":1048576},
 "environments":[{"name":"webenv","current":true,"path":"$settings_path","sha256":"$settings_sha"}]}
JSON
chmod 600 "$TERA_ENVIRONMENTS"
echo 'verify-clean'
"$terra" container verify --clean --report "$reports/clean" --scenario offline-http webenv web /input \
    --addr 127.0.0.1 --port 18082 --no-listing > "$work/clean"
grep -q '"verification_mode":"clean"' "$work/clean"
grep -q '"owns_target":true' "$work/clean"
grep -q '"status":"PASS"' "$work/clean"
"$terra" check "$reports/clean" > "$work/recheck"
private "$work/clean" "$work/recheck"
clean
echo 'run-live'
"$terra" run --name web1 -d --scenario live-http webenv web /input \
    --addr 127.0.0.1 --port 18082 --no-listing > "$work/start"
cdir=${TERA_ENVIRONMENTS}.containers
main_pid=$(cat "$cdir/web1/control/ready")
echo 'verify-live'
rc=0; "$terra" container verify --live web1 --count 3 --timeout-ms 1500 > "$work/live" || rc=$?
if [ "$rc" -ne 0 ]; then echo "live verifier returned $rc"; grep -oE '"outcome":"[a-z_]+"' "$work/live"; exit 1; fi
grep -q '"status":"PASS"' "$work/live"
grep -q '"owns_target":false' "$work/live"
grep -q '"accepted":3' "$work/live"
grep -q '"joined":true' "$work/live"
grep -q '"socket_closed":true' "$work/live"
grep -q '"main_active_at_end":true' "$work/live"
private "$work/live"
live_report=$(find "$reports" -maxdepth 2 -name 'live.json' | head -1)
[ -n "$live_report" ]
private "$live_report"
echo 'verify-live-count1'
"$terra" container verify --live web1 --count 1 --timeout-ms 1500 > "$work/live1"
grep -q '"status":"PASS"' "$work/live1"
pid2=$(cat "$cdir/web1/control/ready")
[ "$pid2" = "$main_pid" ]
self_netns=$(readlink /proc/self/ns/net)
proc_netns=$(readlink "/proc/$main_pid/ns/net")
[ "$proc_netns" != "$self_netns" ]
[ -r /proc/net/tcp ]
if grep -qi ':46A2 ' /proc/net/tcp; then exit 1; fi
echo 'exec-true'
"$terra" exec web1 demo true > "$work/exec"
reject() { rc=0; "$terra" container verify --live web1 "$@" > "$work/reject" 2>&1 || rc=$?; [ "$rc" -eq 2 ] || { echo "rejection returned $rc"; exit 1; }; }
reject --count 0
reject --timeout-ms 3000
reject --host bad
budget=$cdir/web1/control/budget
cp "$budget" "$work/original-budget"
echo verify-generation
sed 's/"generation":1/"generation":9999/' "$work/original-budget" > "$budget"
grep -q '"generation":9999' "$budget"
echo verify-mismatched-generation
rc=0
"$terra" container verify --live web1 --count 1 > "$work/generr" 2>&1 || rc=$?
[ "$rc" -eq 125 ]
grep -q 'generation mismatch' "$work/generr"
cat "$work/original-budget" > "$budget"
echo verify-restored
[ "$(sha "$budget")" = "$(sha "$work/original-budget")" ]
"$terra" container verify --live web1 > "$work/default"
echo verify-default
grep -q '"accepted":1' "$work/default"
grep -q '"main_active_at_end":true' "$work/default"
for kind in timeout interrupt stop; do
  echo "verify-$kind"
  leaf=$(cut -d: -f3 /proc/"$main_pid"/cgroup)
  echo "$leaf" | grep -qE '^/conc-[0-9]+/conc-[0-9]+$'
  group=/sys/fs/cgroup$leaf
  echo 1 > "$group/cgroup.freeze"
  i=0; while [ $i -lt 40 ]; do
    grep -q 'frozen 1' "$group/cgroup.events" && break
    busybox sleep .01; i=$((i+1))
  done
  grep -q 'frozen 1' "$group/cgroup.events" || { echo "not frozen"; exit 1; }
  extra_pid=''
  if [ "$kind" = stop ]; then
    "$terra" exec web1 demo sleep 2 > "$work/extra" &
    extra_pid=$!
    i=0; while [ ! -s "$cdir/web1/control/extra/ready" ] && [ "$i" -lt 40 ]; do busybox sleep .01; i=$((i+1)); done
    child_pid=$(cat "$cdir/web1/control/extra/ready")
  fi
  if [ "$kind" = timeout ]; then ms=100; else ms=1700; fi
  "$terra" container verify --live web1 --count 2 --timeout-ms "$ms" > "$work/sample" &
  runner=$!
  if [ "$kind" = interrupt ] || [ "$kind" = stop ]; then
    seen=0
    i=0
    while [ "$i" -lt 40 ]; do
      for task in /proc/"$runner"/task/*/ns/net; do
        if [ "$(readlink "$task" 2>/dev/null)" = "$proc_netns" ]; then
          seen=1
          break 2
        fi
      done
      busybox sleep .01
      i=$((i+1))
    done
    [ "$seen" = 1 ]
    if [ "$kind" = interrupt ]; then
      reject --count 1
      kill -TERM "$runner"
    else
      "$terra" container stop web1 > "$work/stopped"
    fi
  fi
  vrc=0; wait "$runner" || vrc=$?
  private "$work/sample"
  [ "$vrc" -eq 1 ] || { echo "verifier rc $vrc not 1"; exit 1; }
  grep -q '"status":"UNKNOWN"' "$work/sample"
  grep -q '"owns_target":false' "$work/sample"
  grep -q '"socket_closed":true' "$work/sample"
  case $kind in
    timeout)   grep -q '"outcome":"timeout"'    "$work/sample" ;;
    interrupt) grep -q '"outcome":"interrupted"' "$work/sample" ;;
    stop)      grep -q '"outcome":"stopping"'   "$work/sample" ;;
  esac
  if [ "$kind" = timeout ] || [ "$kind" = interrupt ]; then
    echo 0 > "$group/cgroup.freeze"
    "$terra" container verify --live web1 --count 1 --timeout-ms 1500 > "$work/resumed"
    grep -q '"status":"PASS"' "$work/resumed"
    grep -q '"accepted":1' "$work/resumed"
    [ -e /proc/"$main_pid" ]
  fi
  if [ "$kind" = stop ]; then
    erc=0; wait "$extra_pid" || erc=$?
    [ ! -e "/proc/$child_pid" ]
    [ ! -e "$cdir/web1/control/extra" ]
    [ "$erc" -eq 137 ] || { echo "extra rc $erc not 137"; exit 1; }
    [ ! -e /proc/"$main_pid" ] || { echo "main still alive"; exit 1; }
    [ ! -e /proc/"$extra_pid" ] || { echo "extra still alive"; exit 1; }
  fi
done
reject --count 1
"$terra" container rm web1 > "$work/removed"
clean
# --- bad-digest / mismatch block ---

bad_settings=$work/bad_settings
sed 's|"response_sha256":"'"$digest"'"|"response_sha256":"'"$wrong"'"|' \
    "$settings_path" > "$bad_settings"
chmod 600 "$bad_settings"
bad_sha=$(sha "$bad_settings")

bad_registry=$work/bad_registry
cat > "$bad_registry" <<JSON
{"format_version":1,
 "ceilings":{"cpu_quota_us":50000,"memory_bytes":67108864,"pids":24,"timeout_ms":9000,"scratch_bytes":1048576},
 "environments":[{"name":"webenv","current":true,"path":"$bad_settings","sha256":"$bad_sha"}]}
JSON
chmod 600 "$bad_registry"
export TERA_ENVIRONMENTS=$bad_registry

echo 'verify-offline-bad'
rc=0; "$terra" container verify --clean --report "$reports/badclean" \
    --scenario offline-http webenv web /input \
    --addr 127.0.0.1 --port 18082 --no-listing > "$work/badclean_out" || rc=$?
[ "$rc" -eq 1 ]
grep -q '"status":"FAIL"' "$work/badclean_out"
clean

echo 'run-live-bad'
"$terra" run --name bad -d --scenario live-http webenv web /input \
    --addr 127.0.0.1 --port 18082 --no-listing > "$work/badstart"
cdir=${TERA_ENVIRONMENTS}.containers
bad_main=$(cat "$cdir/bad/control/ready")

echo 'verify-live-bad-1'
rc=0; "$terra" container verify --live bad --count 2 \
    > "$work/badlive1" || rc=$?
[ "$rc" -eq 1 ]
grep -q '"status":"FAIL"' "$work/badlive1"
grep -q '"outcome":"mismatch"' "$work/badlive1"
grep -q '"sent":1' "$work/badlive1"
grep -q '"accepted":0' "$work/badlive1"
grep -q '"socket_closed":true' "$work/badlive1"
grep -q '"main_active_at_end":true' "$work/badlive1"

echo 'verify-live-bad-2'
rc=0; "$terra" container verify --live bad --count 2 \
    > "$work/badlive2" || rc=$?
[ "$rc" -eq 1 ]
grep -q '"status":"FAIL"' "$work/badlive2"
grep -q '"outcome":"mismatch"' "$work/badlive2"
grep -q '"sent":1' "$work/badlive2"
grep -q '"accepted":0' "$work/badlive2"
cur_main=$(cat "$cdir/bad/control/ready")
[ "$cur_main" = "$bad_main" ]
kill -0 "$bad_main" 2>/dev/null
"$terra" container stop bad > "$work/badstop"
"$terra" container rm bad > "$work/badrm"
clean
private "$work/badlive1"
private "$work/badlive2"
private "$reports"/live-*/live.json
echo 'PASS'
