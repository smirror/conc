#!/bin/sh
# Disposable offline Linux guest only. Keep private evidence off the console.
set -eu
terra=$1
work=$(mktemp -d)
trap 'if [ $? = 0 ]; then rm -rf "$work"; else echo "activity diagnostics: $work" >&2; fi' EXIT
base=$work/base
reports=$work/reports
mkdir -m 700 "$reports"
mkdir -p "$base/bin" "$base/proc" "$base/input" "$base/out"
cp "$2" "$base/bin/busybox"
cp /probe "$base/bin/probe"
printf %s private-input-value > "$base/input/private-reference"
printf %s private-outside-value > "$base/private-outside"
chmod 444 "$base/input/private-reference" "$base/private-outside"
echo '+cpu +memory +pids' > /sys/fs/cgroup/cgroup.subtree_control
export TERA_MANAGED=$work/settings
cat > "$TERA_MANAGED" <<JSON
{"format_version":1,"base":"$base","reports":"$reports","programs":{"demo":"/bin/probe"},
 "config":{"timeout_ms":5000,"limits":{"memory_bytes":67108864,"pids":32,"cpu_quota_us":50000},
 "access":{"read":["/input"],"write":["/out"],"execute":["/bin"]},"service":{"port":9000}},
 "network":{"external":false,"loopback":true}}
JSON
chmod 600 "$TERA_MANAGED"

snapshot() {
    find "$report" -type f -exec sha256sum {} \; | sort
    find "$report" -type l -exec ls -ld {} \; | sort
}
view=$work/view
read_report() {
    snapshot > "$work/before"
    code=0
    "$terra" behavior "$report" > "$view" 2>> "$work/err" || code=$?
    [ "$code" = "$1" ]
    snapshot > "$work/after"
    cmp "$work/before" "$work/after"
    if [ "$code" = 2 ]; then [ ! -s "$view" ]; return; fi
    grep -q '"run_id":"' "$view"
    grep -q '"trials":\[' "$view"
    grep -q '"trial_id":"0001"' "$view"
    grep -q '"behavior":{.*"events":\[' "$view"
}
events() {
    if grep -Eiq 'private-|conc\.test|/bin/probe|argv|pid|payload|GET /' "$1"; then exit 1; fi
    tr -d '[:space:]' < "$1" | tr '}' '\n' > "$work/events"
}
# Match all fields on the same event, independent of field order.
event() {
    awk -v fields="$*" 'BEGIN { n=split(fields,f," ") }
        { for(i=1;i<=n && index($0 ",",f[i] ",");i++); if(i>n) found=1 }
        END { exit !found }' "$work/events"
}
managed() {
    report=$reports/${3:-$1}
    code=0
    "$terra" run --behavior --report "$report" -- demo "$1" private-argv > "$work/result" 2>> "$work/err" || code=$?
    [ "$code" = "${2:-0}" ]
    grep -q '"verified":true' "$report/0001/audit.json"
    read_report "$code"
    events "$report/0001/behavior.json"
    events "$view"
    if [ "$code" = 0 ]; then
        grep -q '"status":"PASS"' "$work/result"
        grep -q '"complete":true' "$view"
        grep -q '"coverage":"complete"' "$view"
        event '"kind":"exec" "actor":1'
        if [ "$1" != exec-thread ]; then event '"kind":"exit" "actor":1'; fi
    fi
}
managed quiet
if grep -q '"kind":"network"' "$view"; then exit 1; fi
managed http
event '"kind":"network" "actor":1 "action":"connect" "protocol":"tcp" "family":"ipv4" "address":"127.0.0.1" "port":9000 "outcome":"ok"'
managed exec-thread
event '"kind":"replaced" "actor":1 "by":2'
event '"kind":"exec" "actor":2'
event '"kind":"network" "actor":2 "action":"connect" "port":9000 "outcome":"ok"'
event '"kind":"exit" "actor":2'
managed child
event '"kind":"spawn" "actor":1 "child":2'
event '"kind":"exec" "actor":2'
event '"kind":"network" "actor":2 "action":"connect" "protocol":"tcp" "address":"192.0.2.2" "port":9001 "outcome":"denied" "basis":"tcp_port"'
event '"kind":"exit" "actor":2'
managed restricted
blocked='"kind":"network" "action":"socket" "outcome":"denied" "basis":"socket_filter" "address":null "port":null'
event "$blocked" '"family":"ipv6" "protocol":"tcp"'
event "$blocked" '"family":"ipv4" "protocol":"udp"'

managed bind
event '"kind":"network" "action":"bind" "protocol":"tcp" "address":"127.0.0.1" "port":9002 "outcome":"denied" "basis":"tcp_bind"'
managed absent
event '"kind":"exec_failed" "actor":2'

file_event() {
    id=$(printf %s "$1" | sha256sum | cut -d' ' -f1)
    event '"kind":"file" "actor":1' "\"path_id\":\"$id\"" "\"action\":\"$2\"" "\"outcome\":\"$3\""
}
managed files
file_event /input/private-reference read ok
file_event /input/private-reference inspect ok
file_event /input/private-missing inspect failed
file_event /private-outside read denied
file_event /input/private-missing read failed
file_event /out/private-transient create ok
file_event /out/private-transient remove ok
file_event /out/private-retained create ok
if file_event /out/private-retained remove ok; then exit 1; fi
# Only the surviving output is present in the final layer diff, with the
# same identifier used for its creation attempt. No content digest is needed.
retained=$(printf %s /out/private-retained | sha256sum | cut -d' ' -f1)
transient=$(printf %s /out/private-transient | sha256sum | cut -d' ' -f1)
event '"change":"added"' "\"path_id\":\"$retained\""
if grep '"change":' "$work/events" | grep -q "$transient"; then exit 1; fi
# Recompute the sample count and maximum from the independent sample series.
number() { grep -o "\"$1\":[0-9]*" "$view" | cut -d: -f2; }
series=$report/0001/samples.json
grep -o '"memory_bytes":[0-9][0-9]*' "$series" | cut -d: -f2 > "$work/memory"
[ "$(number sample_count)" -ge 2 ]
[ "$(number sample_count)" = "$(wc -l < "$work/memory" | tr -d ' ')" ]
[ "$(number sampled_max_bytes)" = "$(sort -rn "$work/memory" | head -1)" ]
[ "$(number sampled_max_bytes)" -gt 0 ]
[ "$(number memory_peak_bytes)" -ge "$(number sampled_max_bytes)" ]
[ "$(number memory_peak_bytes)" -ge 6291456 ]
[ "$(number cpu_total_us)" -gt 0 ]
echo "activity: terminal CPU us=$(number cpu_total_us) kernel peak=$(number memory_peak_bytes) sampled max=$(number sampled_max_bytes) samples=$(number sample_count)"

# A rehashed terminal total cannot be smaller than an observed CPU sample.
grep -q '"cpu_usage_us":[1-9]' "$series"
data=$report/0001/behavior.json
end=$report/run-end.json
cp "$data" "$work/resources"
cp "$end" "$work/receipt"
old=$(sha256sum "$data" | cut -d' ' -f1)
sed 's/"cpu_total_us":[0-9]*/"cpu_total_us":0/' "$work/resources" > "$data"
new=$(sha256sum "$data" | cut -d' ' -f1)
sed "s/$old/$new/" "$work/receipt" > "$end"
read_report 2
cp "$work/resources" "$data"
cp "$work/receipt" "$end"
read_report 0

managed relative 1
grep -q '"status":"UNKNOWN"' "$work/result"
grep -q '"complete":false' "$view"
grep -q '"coverage":"partial"' "$view"
grep -q '"gaps":\["path"\]' "$view"
event '"kind":"exit" "actor":1 "code":0'

# Trusted control: service creates an isolated netns, without managed socket restrictions.
echo '{"timeout_ms":5000,"service":{"port":9000,"dns":true}}' > "$work/config"
"$terra" run "$base" --config "$work/config" --behavior "$work/raw.json" -- /bin/probe dns > "$work/control" 2>> "$work/err"
[ "$(stat -c %a "$work/raw.json")" = 600 ]
for field in cpu_total_us memory_peak_bytes sampled_max_bytes; do
    grep -q "\"$field\":null" "$work/raw.json"
done
events "$work/raw.json"
dns='"protocol":"udp" "family":"ipv4" "address":"127.0.0.1" "port":53 "outcome":"ok"'
event '"kind":"network" "action":"connect"' "$dns"
event '"kind":"network" "action":"dns_query_header"' "$dns"
[ "$(grep -c '"action":"dns_query_header"' "$work/events")" = 3 ]
event '"action":"connect" "port":9003 "outcome":"failed" "basis":null'
sent='"kind":"network" "action":"send" "protocol":"udp" "outcome":"ok"'
event "$sent" '"family":"ipv6" "address":"::1" "port":9002'

# When a worker replaces a leader blocked in connect, the latter has no
# separate exit status. Losing that syscall must never produce complete evidence.
"$terra" run "$base" --config "$work/config" --behavior "$work/blocked.json" -- /bin/probe exec-blocked > "$work/blocked" 2>> "$work/err"
events "$work/blocked.json"
grep -q '"interrupted"' "$work/blocked.json"
event '"kind":"replaced" "actor":1 "by":2'
event '"kind":"network" "actor":2 "action":"connect" "port":9000 "outcome":"ok"'
event '"kind":"exit" "actor":2 "code":0'

# The parent's descriptor now refers to TCP, not the UDP socket it created.
"$terra" run "$base" --config "$work/config" --behavior "$work/shared.json" -- /bin/probe replace > "$work/shared" 2>> "$work/err"
events "$work/shared.json"
if event '"action":"connect" "protocol":"udp"'; then exit 1; fi
if ! event '"actor":1 "action":"connect" "protocol":"tcp" "address":"127.0.0.1" "port":9000 "outcome":"ok"'; then
    grep -q '"gaps":\["' "$work/events"
fi

managed loss 1
grep -q '"status":"UNKNOWN"' "$work/result"
grep -q '"complete":false' "$view"
grep -q '"coverage":"partial"' "$view"
grep -q '"gaps":\["truncated"\]' "$view"
[ "$(grep -c '"kind":' "$work/events")" = 2048 ]

# Flooding the observation loop must not starve a mandatory deadline or
# prevent reaping. Both descendants and their threads loop for 4s if left alone.
echo '{"timeout_ms":300,"service":{"port":9000}}' > "$work/short"
code=0
read -r start rest < /proc/uptime
"$terra" run "$base" --config "$work/short" --behavior "$work/timeout.json" -- /bin/probe flood > "$work/active" 2>> "$work/err" || code=$?
[ "$code" = 124 ]
awk -v start="$start" '{exit ($1-start < 0.28 || $1-start > 2)}' /proc/uptime
[ "$(grep -cx active "$work/active")" = 4 ]
events "$work/timeout.json"
[ "$(grep -c '"kind":"spawn"' "$work/events")" -ge 4 ]
grep -q '"signal":9' "$work/timeout.json"
[ -z "$(find /sys/fs/cgroup -name 'conc-*')" ]

# Independent captures: same command, service and base, not the same samples.
capture() {
    managed "compare-$1" "${3:-0}" "$2"
    [ "$(number sample_count)" -ge 2 ]
}
capture http first
capture http again
capture child persistent
capture relative partial 1
capture quiet baseline
"$terra" run --report "$reports/legacy" -- demo compare-quiet private-argv > "$work/result" 2>> "$work/err"
printf %s private-extra > "$base/input/private-extra"
capture quiet input-change
rm "$base/input/private-extra"
printf %s private-seed > "$base/out/private-seed"
capture quiet seed-change
rm "$base/out/private-seed"
# Identity controls, not inference: change only a synthetic model input, then
# only the regular executable (ELF permits non-loaded trailing bytes).
printf %s synthetic-v1 > "$base/input/model.bin"
capture quiet model-one
printf %s synthetic-v2 > "$base/input/model.bin"
capture quiet model-two
rm "$base/input/model.bin"
mv "$base/bin/probe" "$work/original-probe"
cp "$work/original-probe" "$base/bin/probe"
printf %s synthetic-build >> "$base/bin/probe"
capture quiet app-change
mv "$work/original-probe" "$base/bin/probe"

# Witness both destinations without changing argv, inputs or saved evidence.
ten= eleven=
for i in $(seq 1 16); do
    capture destination "dest-$i"
    [ "$(grep -c '"action":"connect"' "$work/events")" = 1 ]
    denied='"kind":"network" "action":"connect" "protocol":"tcp" "port":9001 "outcome":"denied" "basis":"tcp_port"'
    if event "$denied" '"address":"192.0.2.10"'; then
        ten=dest-$i
    else
        event "$denied" '"address":"192.0.2.11"'
        eleven=dest-$i
    fi
    if [ -n "$ten" ] && [ -n "$eleven" ]; then break; fi
done
[ -n "$ten" ] && [ -n "$eleven" ] || exit 1

snapshot_pair() (
    report=$reports/$1; snapshot
    report=$reports/$2; snapshot
)
compare_behavior() {
    snapshot_pair "$1" "$2" > "$work/before"
    code=0
    "$terra" scenario compare --behavior "$reports/$1" "$reports/$2" > "$view" 2>> "$work/err" || code=$?
    snapshot_pair "$1" "$2" > "$work/after"
    cmp "$work/before" "$work/after"
    [ "$code" = "$3" ]
    if [ "$code" = 2 ]; then [ ! -s "$view" ]; return; fi
    if grep -Eiq 'private-|conc\.test|/bin/probe|pid|payload|GET /' "$view"; then exit 1; fi
    grep -q '"trials":\[{.*"status":"'"$4"'"' "$view"
    if [ "$4" = environment_changed ]; then
        grep -Eq '"fields":\[[^]]*"'"$5"'"' "$view"
    fi
}
# Changing B's grants must not repartition the exact same base for A.
mkdir "$base/cache"
pair() {
    cat > "$work/pair" <<JSON
{"count":1,"parallel":1,"cases":[
 {"name":"A","command":["/bin/probe","compare-quiet"],"behavior":true,"monitor":true,"audit":true,
 "config":{"timeout_ms":5000,"limits":{"memory_bytes":67108864,"pids":32,"cpu_quota_us":50000},"access":{"read":["/input"],"write":["/out"],"execute":["/bin"]}},"expect":{"exit":0}},
 {"name":"B","command":["/bin/probe","compare-quiet"],"behavior":true,"monitor":true,"audit":true,
 "config":{"timeout_ms":5000,"limits":{"memory_bytes":67108864,"pids":32,"cpu_quota_us":50000},"access":{"read":["/input"],"write":[$2],"execute":["/bin"]}},"expect":{"exit":0}}]}
JSON
    "$terra" scenario test "$base" "$work/pair" "$reports/$1" > "$work/result" 2>> "$work/err"
}
pair pair-a '"/out"'
pair pair-b '"/out","/cache"'
compare_behavior pair-a pair-b 1 same
grep -q '"status":"environment_changed"' "$view"
rmdir "$base/cache"
# Even the configured executable and managed settings are unavailable offline.
mv "$base" "$work/offline"
mv "$TERA_MANAGED" "$work/offline-settings"
saved_check() (
    report=$reports/$1
    expected=$2 status=$3
    shift 3
    for profile in standard strict lifecycle; do
        snapshot > "$work/before"
        code=0
        "$terra" check "$report" --profile "$profile" "$@" > "$view" 2>> "$work/err" || code=$?
        snapshot > "$work/after"
        cmp "$work/before" "$work/after"
        [ "$code" = "$expected" ]
        # Strip nested checks and findings before matching the overall verdict.
        awk '{sub(/^\{/, ""); sub(/\}$/, ""); while (gsub(/\{[^{}]*\}/, "")) {} print}' "$view" |
            grep -q "\"status\":\"$status\""
    done
)
saved_check baseline 0 PASS
saved_check legacy 0 PASS
saved_check partial 1 UNKNOWN
(
  rc=0; "$terra" scenario compare --scope "$reports/legacy" "$reports/partial" > "$work/legacy_scope" || rc=$?
  [ "$rc" -eq 1 ]
  grep -qF '"status":"UNKNOWN"' "$work/legacy_scope"
  grep -qF '"comparison":"unknown"' "$work/legacy_scope"
  grep -qF '"regression":false' "$work/legacy_scope"
  grep -qF '"comparable":false' "$work/legacy_scope"
  rc=0; "$terra" check --scope "$reports/legacy" > "$work/check_legacy_scope" 2>&1 || rc=$?
  [ "$rc" -eq 1 ]
  grep -qF '"status":"UNKNOWN"' "$work/check_legacy_scope"
)
saved_check legacy 0 PASS
saved_check loss 1 UNKNOWN
id=$(sed -n 's/.*"run_id":"\([0-9a-f]*\)".*/\1/p' "$reports/partial/run.json")
cat > "$work/srt" <<JSON
{"format_version":1,"source":"srt","run_id":"$id","records":[
 {"ordinal":1,"source":"srt","run_id":"$id","trial_id":"0001","event":{"line":"denied","timestamp":1}}]}
JSON
saved_check partial 1 FAIL --srt "$work/srt"
compare_behavior first again 0 same
compare_behavior persistent persistent 1 persistent_violation
compare_behavior "$ten" "$eleven" 1 regression
compare_behavior partial partial 1 unknown
compare_behavior baseline legacy 1 unknown
compare_behavior baseline first 1 environment_changed argv
compare_behavior baseline input-change 1 environment_changed inputs
compare_behavior baseline seed-change 1 environment_changed initial_state
compare_behavior model-one model-two 1 environment_changed model
grep -q '"fields":\["model"\]' "$view"
compare_behavior baseline app-change 1 environment_changed application
grep -q '"fields":\["application"\]' "$view"
data=$reports/again/0001/behavior.json
cp "$data" "$work/untouched"
printf ' ' >> "$data"
compare_behavior first again 2
cp "$work/untouched" "$data"
compare_behavior first again 0 same
mv "$work/offline-settings" "$TERA_MANAGED"
mv "$work/offline" "$base"
echo 'activity: offline behavior comparison, denied destination and preconditions: OK'

# Kill only the supervisor we own after the target has passed its release
# gate. No final trace is not a complete empty trace. No helper may survive.
report=$reports/interrupted
sed -i 's@"demo":"/bin/probe"@"demo":"/bin/busybox"@' "$TERA_MANAGED"
"$terra" run --behavior --report "$report" -- demo sh -c 'echo ready; exec busybox sleep 30' > "$work/interrupted" 2>> "$work/err" &
runner=$!
for i in $(seq 1 150); do
    [ ! -s "$report/0001/stdout" ] || break
    sleep 0.01
done
grep -qx ready "$report/0001/stdout"
only_child() {
    awk '{for (i=1;i<=NF;i++) {child=$i; n++}}
         END {if (n!=1 || child !~ /^[1-9][0-9]*$/) exit 1; print child}' /proc/"$1"/task/*/children
}
supervisor=$(only_child "$runner")
workload=$(only_child "$supervisor")
[ "$(awk '/^PPid:/{print $2}' "/proc/$supervisor/status")" = "$runner" ]
[ "$(awk '/^TracerPid:/{print $2}' "/proc/$workload/status")" = "$supervisor" ]
kill -KILL "$supervisor"
if wait "$runner"; then exit 1; fi
[ ! -e "/proc/$workload" ]
[ ! -e "$report/0001/.branch" ]
[ -z "$(find /sys/fs/cgroup -name 'conc-*')" ]
code=0
"$terra" behavior "$report" > "$view" 2>> "$work/err" || code=$?
[ "$code" = 1 ]
grep -q '"coverage":"unknown"' "$view"
echo 'activity: interrupted observer: missing evidence, workload recovered: OK'

report=$reports/http
data=$report/0001/behavior.json
cp "$data" "$work/original"
# A matching receipt is not enough: the private outcome proves exit 0.
end=$report/run-end.json
cp "$end" "$work/end"
old=$(sha256sum "$data" | cut -d' ' -f1)
sed 's/"code":0/"code":42/' "$work/original" > "$data"
grep -q '"code":42' "$data"
new=$(sha256sum "$data" | cut -d' ' -f1)
sed "s/$old/$new/" "$work/end" > "$end"
grep -q "\"behavior_sha256\":\"$new\"" "$end"
read_report 2
sed 's/"address":"127.0.0.1","port":9000/"address":null,"port":null/' "$work/original" > "$data"
new=$(sha256sum "$data" | cut -d' ' -f1)
[ "$new" != "$old" ]
sed "s/$old/$new/" "$work/end" > "$end"
read_report 2
cp "$work/end" "$end"
cp "$work/original" "$data"
read_report 0
cp "$reports/quiet/0001/behavior.json" "$data"
read_report 2
rm "$data"
ln -s "$work/original" "$data"
read_report 2
echo 'activity: verified process and network evidence, observation loss and tamper rejection: OK'
