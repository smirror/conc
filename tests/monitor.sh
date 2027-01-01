#!/bin/sh
set -eu
terra=$1
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
base=$work/base
mkdir -p "$base/proc" "$base/bin"
cp "$2" "$base/bin/busybox"

# Only a confirmed execution can publish an observation. A voluntary exit
# has the same shell status as an executable that could not be found.
observe_127() {
    kind=$1
    shift
    code=0
    "$terra" run "$base" --observe "$work/$kind" -- "$@" 2>"$work/err" || code=$?
    [ "$code" = 127 ] || exit 1
}
observe_127 missing /bin/missing
observe_127 voluntary /bin/busybox sh -c 'exit 127'
[ ! -e "$work/missing" ]
grep -q '"signal":null' "$work/voluntary"
grep -q '"timed_out":false' "$work/voluntary"
grep -q '"injected":false' "$work/voluntary"
echo 'observe: missing executable has no record; voluntary 127 confirmed: OK'

dd if=/dev/zero of="$base/in" bs=1048576 count=4 2>/dev/null
echo '+cpu +memory' > /sys/fs/cgroup/cgroup.subtree_control
cat > "$base/cpu" <<'AWK'
BEGIN {for(i=0;i<3000000;i++) x+=i}
AWK
cat > "$work/suite" <<'JSON'
{"count":1,"parallel":1,"cases":[
 {"monitor":true,"command":["/bin/busybox","sleep","0.4"],"config":{"timeout_ms":3000,"limits":{"memory_bytes":67108864}},"expect":{"exit":0}},
 {"monitor":true,"command":["/bin/busybox","sh","-ec","busybox awk -f /cpu; busybox sleep 0.2"],"config":{"timeout_ms":3000,"limits":{"memory_bytes":67108864}},"expect":{"exit":0}},
 {"monitor":true,"command":["/bin/busybox","sh","-ec","busybox dd if=/in of=/out bs=65536 2>/outlog; busybox rm /outlog; busybox sleep 0.3"],"config":{"timeout_ms":3000,"limits":{"memory_bytes":67108864}},"expect":{"exit":0}},
 {"monitor":true,"command":["/bin/busybox","true"],"config":{"timeout_ms":3000},"expect":{"exit":0}},
 {"monitor":true,"command":["/bin/busybox","sleep","1"],"config":{"timeout_ms":180},"expect":{"exit":124}},
 {"monitor":true,"termination":{"kind":"kill","after_ms":100},"command":["/bin/busybox","sleep","1"],"config":{"timeout_ms":1000,"limits":{"memory_bytes":67108864}},"expect":{"exit":137}}
]}
JSON
for report in a b; do
    "$terra" scenario test "$base" "$work/suite" "$work/$report" >/dev/null || { find "$work/$report" -name stderr -exec cat {} \;; exit 1; }
done
for id in 0001 0002 0003 0005 0006; do
    [ "$(grep -o '"elapsed_us"' "$work/a/$id/samples.json" | wc -l)" -ge 2 ]
done
grep -q '"samples":\[' "$work/a/0004/samples.json"
grep -q '"cpu_usage_us":null' "$work/a/0005/samples.json"
grep -q '"wchar_bytes":0' "$work/a/0001/samples.json"
max() { grep -o "\"$2\":[0-9]*" "$work/a/$1/samples.json" | cut -d: -f2 | sort -n | tail -1; }
idle=$(max 0001 cpu_usage_us);busy=$(max 0002 cpu_usage_us)
low=$(max 0001 memory_bytes);high=$(max 0003 memory_bytes)
reads=$(max 0003 rchar_bytes);writes=$(max 0003 wchar_bytes)
echo "peak samples cpu_us=$idle/$busy memory_bytes=$low/$high read=$reads write=$writes"
[ "$busy" -gt $((idle + 10000)) ]
[ "$high" -gt $((low + 2000000)) ]
[ "$reads" -ge 4194304 ] && [ "$writes" -ge 4194304 ] || exit 1
"$terra" scenario compare "$work/a" "$work/b" | grep -q '"equal":true'
"$terra" scenario limits "$work/a" > "$work/stable"
grep -q '"outcome":"matched"' "$work/stable"
# Change only our own delegated parent, after the child has passed its startup
# audit. CPU periods differ between the requested and the inherited limits.
parent=/sys/fs/cgroup/tera-monitor-$$
mkdir "$parent"
echo '+cpu +memory +pids' > /sys/fs/cgroup/cgroup.subtree_control
echo '+cpu +memory +pids' > "$parent/cgroup.subtree_control"
cat > "$work/live" <<JSON
{"count":1,"parallel":1,"cases":[{"audit":true,"monitor":true,
 "command":["/bin/busybox","sh","-ec","echo ready; busybox sleep 1"],
 "config":{"timeout_ms":4000,"limits":{"parent":"$parent","cpu_quota_us":80000,"memory_bytes":67108864,"pids":16}},
 "expect":{"exit":0}}]}
JSON
"$terra" scenario test "$base" "$work/live" "$work/steady" >/dev/null
"$terra" scenario limits "$work/steady" > "$work/verified"
"$terra" scenario compare --regressions-only --same-inputs "$work/steady" "$work/steady" >/dev/null
"$terra" scenario test "$base" "$work/live" "$work/drift" > "$work/run-log" 2>&1 &
live=$!
for i in $(seq 1 100); do [ ! -s "$work/drift/0001/stdout" ] || break; sleep 0.01; done
grep -qx ready "$work/drift/0001/stdout"
sleep 0.1
echo '50001 200000' > "$parent/cpu.max"
echo 33554432 > "$parent/memory.max"
echo 8 > "$parent/pids.max"
wait "$live"
rmdir "$parent"
code=0; "$terra" scenario limits "$work/drift" > "$work/changed" || code=$?
[ "$code" = 1 ]
for effective in 5000100000/200000 33554432 8; do
    grep -q "\"effective\":\"$effective\"" "$work/changed"
done
[ "$(grep -o '"ancestor":true' "$work/changed" | wc -l)" -eq 3 ]
grep -q '"effective":"80000"' "$work/drift/0001/samples.json"
"$terra" scenario compare "$work/steady" "$work/drift" | grep -q '"equal":true'
code=0; "$terra" scenario compare --regressions-only --same-inputs "$work/steady" "$work/drift" 2> "$work/strict" || code=$?
[ "$code" = 2 ] && grep -q 'sampled limits differ' "$work/strict" || exit 1
echo 'limits: stable then changed ancestor CPU, memory and PIDs; strict gate refused, usage ignored: OK'
printf x >> "$work/a/0001/samples.json"
code=0; "$terra" scenario compare "$work/a" "$work/b" 2> "$work/error" || code=$?
[ "$code" = 2 ] && grep -q 'resource samples' "$work/error" || exit 1
"$terra" scenario test "$base" "$work/suite" "$work/interrupt" > "$work/log" 2>&1 &
pid=$!
for i in $(seq 1 100); do [ ! -e "$work/interrupt/0001/stdout" ] || break; sleep 0.005; done
kill -TERM "$pid"
code=0;wait "$pid" || code=$?
[ "$code" = 125 ]
grep -q 'trials interrupted' "$work/log"
[ -s "$work/interrupt/0001/samples.json" ]
[ ! -e "$work/interrupt/summary.json" ]
[ -z "$(find "$work" -name .branch)" ]
[ -z "$(find /sys/fs/cgroup -type d -name 'conc-*')" ]
echo 'monitor: repeated samples, idle/busy, unavailable vs zero, short, timeout, kill, integrity, interrupt cleanup: OK'
