#!/bin/sh
# Disposable offline guest only. Leave private evidence on the guest tmpfs.
set -eu
umask 077
phase=setup
trap 'if [ $? != 0 ]; then echo "llm: failed during $phase"; fi' EXIT
exec 2>/dev/null
[ "${1:-}" = /terra ] && [ -x /terra ] || exit 1
grep -q ' /tmp tmpfs ' /proc/mounts
for dev in /sys/class/net/*; do [ ! -e "$dev/device" ]; done
[ -z "$(ip route)" ] && [ -z "$(ip -6 route | grep -v ' dev lo ')" ] || exit 1
work=$(mktemp -d /tmp/llm.XXXXXX)
reports=$work/reports
mkdir "$reports"
export TERA_MANAGED=$work/settings
echo '+cpu +memory +pids' > /sys/fs/cgroup/cgroup.subtree_control
printf 'READY\nINFER\n' > "$work/progress"
model_id=$(printf %s /input/model.bin | sha256sum | cut -d' ' -f1)

pair() {
    phase=staging
    base=$work/base-$1-$2
    mkdir "$base"
    mkdir -m 755 "$base/bin" "$base/input" "$base/proc" "$base/out"
    for src in "/engine-$1" "/model-$2"; do
        [ -f "$src" ] && [ ! -L "$src" ] || exit 1
    done
    cp "/engine-$1" "$base/bin/infer"
    cp "/model-$2" "$base/input/model.bin"
    chmod 555 "$base/bin/infer"
    chmod 444 "$base/input/model.bin"
    cat > "$TERA_MANAGED" <<JSON
{"format_version":1,"base":"$base","reports":"$reports","programs":{"infer":"/bin/infer"},
 "config":{"timeout_ms":9000,"limits":{"memory_bytes":402653184,"pids":1,"cpu_quota_us":100000},
 "access":{"read":["/input"],"write":["/out"],"execute":["/bin"]}},
 "network":{"external":false,"loopback":false}}
JSON
}

clean() {
    [ -z "$(find /sys/fs/cgroup -type d -name 'conc-*')" ]
    [ -z "$(find "$work" -name .branch)" ]
    if grep -Fq "$work/" /proc/self/mountinfo || grep -qx infer /proc/[0-9]*/comm; then exit 1; fi
}

# Wait cheaply through base hashing. Once the group exists use only builtins:
# INFER is flushed after the first forward, before the three predictions.
interrupt() {
    i=0
    while [ "$i" -lt 1000 ]; do
        set -- /sys/fs/cgroup/conc-*
        if [ -d "$1" ]; then break; fi
        kill -0 "$runner"
        sleep 0.01
        i=$((i+1))
    done
    [ "$#" = 1 ] && [ -d "$1" ] || exit 1
    group=$1
    before=
    i=0
    while [ "$i" -lt 50000 ]; do
        i=$((i+1))
        read -r pid < "$group/cgroup.procs" || continue
        proc=/proc/$pid
        read -r comm < "$proc/comm" || continue
        [ "$comm" = infer ] || continue
        if [ -z "$before" ] && [ ! -s "$stdout" ] && [ -r "$proc/io" ]; then
            read -r label before < "$proc/io"
            [ "$label" = rchar: ]
        fi
        [ -s "$stdout" ] || continue
        {
            read -r first || continue
            read -r second || continue
            extra=
            if read -r extra || [ -n "$extra" ]; then exit 1; fi
        } < "$stdout"
        [ "$first" = READY ] && [ "$second" = INFER ] || exit 1
        [ -p "$proc/fd/0" ]
        mapped=no
        while IFS= read -r line; do
            case $line in */input/model.bin) mapped=yes; break ;; esac
        done < "$proc/maps"
        [ "$mapped" = yes ]
        if [ -n "$before" ]; then
            read -r label after < "$proc/io"
            [ "$((after-before))" -ge 8 ]
        fi
        kill -TERM "$runner"
        return
    done
    exit 1
}

# Check fields on a single event, independent of JSON key order.
event() {
    awk -v fields="$*" 'BEGIN { n=split(fields,f," ") }
        { for(i=1;i<=n && index($0 ",",f[i] ",");i++); if(i>n) found=1 }
        END { exit !found }' "$work/events"
}
run_case() {
    phase=$1
    clean
    report=$reports/$1
    trial=$report/0001
    stdout=$trial/stdout
    out=$work/$1.json
    /terra run --scenario offline-llm --report "$report" -- infer > "$out" &
    runner=$!
    if [ "$1" = interrupt ]; then interrupt; fi
    code=0
    wait "$runner" || code=$?
    clean
    if grep -Eq 'recovery_required|host_pid|/bin/infer|/input/model|/tmp/|READY|INFER|STOPPED|"[a-f0-9]{24}"' "$out"; then exit 1; fi
    audit=$trial/audit.json
    grep -q '"verified":true' "$audit"
    tr '}' '\n' < "$audit" > "$work/events"
    for ns in pid mnt net; do event "\"property\":\"$ns\"" '"observed":"isolated"'; done
    event '"property":"access.tcp"' '"observed":"denied"'
    if grep -q 'access.peer' "$audit"; then exit 1; fi
    target=$(sed -n 's/.*"host_pid":\([0-9]*\).*/\1/p' "$audit")
    [ -n "$target" ] && [ ! -e "/proc/$target" ] || exit 1
    tr '}' '\n' < "$out" > "$work/events"
    event '"stage":"cleanup"' '"source":"environment"' '"outcome":"ok"'
    status=$(sed -n 's/.*"status":"\([A-Z]*\)".*/\1/p' "$out")
    if [ "$1" = interrupt ]; then
        [ "$pid" = "$target" ]
        [ "$code" = 1 ] && [ "$status" = ERROR ] || exit 1
        grep -q '"interrupted":true' "$out"
        grep -q '"complete":false' "$out"
        cmp -s "$work/progress" "$stdout"
        return
    fi
    [ "$code" = 0 ] && [ "$status" = PASS ] || exit 1
    grep -q '"complete":true' "$out"
    event '"stage":"enforce"' '"source":"enforcement"' '"outcome":"ok"'
    event '"stage":"observe"' '"source":"observer"' '"outcome":"ok"'
    grep -q '"behavior_coverage":"complete"' "$out"
    grep -q '"model_open_observed":true' "$out"
    grep -q '"client_role":"test_client"' "$out"
    sed -n 's/.*"service":{\([^{}]*\)}.*/\1,/p' "$out" > "$work/service"
    for key in ready requested response_valid waited stop_sent stopped; do
        grep -q "\"$key\":true," "$work/service"
    done
    [ "$(wc -c < "$stdout")" -eq 45 ]
    awk 'NR==1 && $0=="READY" || NR==2 && $0=="INFER" ||
         NR==3 && length==24 && /^[0-9a-f]+$/ || NR==4 && $0=="STOPPED" {next}
         {exit 1} END {if(NR!=4) exit 1}' "$stdout"
    # The monitor uses a fixed 20 ms sampling interval, not a config option.
    grep -q '"interval_ms":20,' "$trial/samples.json"
}

snapshot() {
    find "$reports" -type f -exec sha256sum {} \; | sort
    find "$reports" -type l -exec ls -ld {} \; | sort
}
behavior() {
    phase=behavior
    /terra behavior "$reports/$1" > "$work/view"
    grep -q '"complete":true' "$work/view"
    grep -q '"coverage":"complete"' "$work/view"
    for profile in standard strict lifecycle; do
        /terra check "$reports/$1" --profile "$profile" > "$work/check"
        grep -q '"model_open_observed":true' "$work/check"
    done
    for key in cpu_total_us memory_peak_bytes; do grep -q "\"$key\":[1-9]" "$work/view"; done
    cpu=$(sed -n 's/.*"cpu_total_us":\([0-9]*\).*/\1/p' "$work/view")
    peak=$(sed -n 's/.*"memory_peak_bytes":\([0-9]*\).*/\1/p' "$work/view")
    echo "llm: $1 complete, cpu_us=$cpu peak_bytes=$peak"
    tr '}' '\n' < "$work/view" > "$work/events"
    event '"kind":"exec"' '"actor":1'
    event '"kind":"file"' '"actor":1' '"action":"read"' '"outcome":"ok"' "\"path_id\":\"$model_id\""
    event '"kind":"exit"' '"actor":1' '"code":0'
    if grep -q '"kind":"network"' "$work/view"; then exit 1; fi
}
compare() {
    phase=comparison
    code=0
    /terra scenario compare --behavior "$reports/first" "$reports/$1" > "$work/view" || code=$?
    [ "$code" = "$2" ]
    grep -Fq "\"status\":\"$3\"" "$work/view"
    grep -Fq "\"fields\":[$4]" "$work/view"
}

# Same-size untrusted checkpoint: refuse before creating a report or starting
# the loader. This is a separate empty control, never an edited public model.
pair a a
phase=bad-model
mkdir -p "$work/control/input"
cp -R "$base/bin" "$work/control/"
truncate -s 60816028 "$work/control/input/model.bin"
sed "s@\"base\":\"$base\"@\"base\":\"$work/control\"@" "$TERA_MANAGED" > "$work/untrusted"
code=0
TERA_MANAGED=$work/untrusted /terra run --scenario offline-llm --report "$reports/bad" -- infer > "$work/rejection" || code=$?
# A provenance failure during report preparation is a runtime refusal.
echo "llm: bad checkpoint exit=$code"
[ "$code" = 125 ] && [ ! -e "$reports/bad" ] || exit 1
run_case first
run_case repeat
pair a b
run_case interrupt
run_case recovery
pair b a
run_case engine
cmp -s "$reports/first/0001/stdout" "$reports/repeat/0001/stdout"
if cmp -s "$reports/first/0001/stdout" "$reports/recovery/0001/stdout"; then
    echo 'llm: model change, same predictions'
else
    echo 'llm: model change, different predictions'
fi
snapshot > "$work/before"
for name in first repeat recovery engine; do behavior "$name"; done
compare repeat 0 same ''
compare recovery 1 environment_changed '"model"'
compare engine 1 environment_changed '"application"'
snapshot > "$work/after"
cmp -s "$work/before" "$work/after"
clean
echo 'llm: offline inference, interruption, recovery and comparison: OK'
