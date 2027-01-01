#!/bin/sh
# Disposable offline guest only. Never remove a cgroup using a reported path.
set -eu
[ "$1" = /terra ] && [ -x /server ] && [ -r /stage ] || exit 1
terra=$1
work=$(mktemp -d)
trap 'if [ $? = 0 ]; then rm -rf "$work"; else echo "service diagnostics: $work" >&2; fi' EXIT
base=$work/base
reports=$work/reports
mkdir -m 700 "$reports"
mkdir -p "$base/bin" "$base/proc" "$base/input" "$base/out"
cp /server "$base/bin/server"
echo '+cpu +memory +pids' > /sys/fs/cgroup/cgroup.subtree_control
export TERA_MANAGED=$work/settings
# Leave no spare PID for a helper or network peer in the target cgroup.
cat > "$TERA_MANAGED" <<JSON
{"format_version":1,"base":"$base","reports":"$reports","programs":{"demo":"/bin/server"},
 "config":{"timeout_ms":5000,"limits":{"memory_bytes":67108864,"pids":1,"cpu_quota_us":50000},
 "access":{"read":["/input"],"write":["/out"],"execute":["/bin"]}},
 "network":{"external":false,"loopback":false}}
JSON
chmod 600 "$TERA_MANAGED"

clean() {
    [ -z "$(find /sys/fs/cgroup -type d -name 'conc-*')" ]
    [ -z "$(find "$work" -name .branch)" ]
    if grep -Fq "$work/" /proc/self/mountinfo; then exit 1; fi
    if grep -qx server /proc/[0-9]*/comm 2>/dev/null; then exit 1; fi
}
identity() { stat -Lc '%d:%i' "$1"; }
# Observe the actual exec, not just a report directory or a pre-exec audit.
live_server() {
    for i in $(seq 1 150); do
        set -- /sys/fs/cgroup/conc-*
        if [ "$#" = 1 ] && [ -d "$1" ] && read -r pid < "$1/cgroup.procs" &&
            grep -qx server "/proc/$pid/comm" 2>/dev/null; then
            group=$1
            [ "$(cat "$group/cgroup.procs")" = "$pid" ]
            grep -qx 'populated 1' "$group/cgroup.events"
            return
        fi
        sleep 0.01
    done
    exit 1
}
field() { grep -q "\"$1\":$2," "$work/fields"; }
run_case() {
    clean
    report=$reports/$1
    trial=$report/0001
    out=$work/$1.json
    mode=${2:-$1}
    read -r start rest < /proc/uptime
    "$terra" run --scenario offline-service --report "$report" -- demo "$mode" > "$out" 2>> "$work/err" &
    runner=$!
    case $1 in
        interrupt)
            live_server
            kill -TERM "$runner" ;;
        retained)
            live_server
            name=${group##*/}
            echo "$name" | grep -Eq '^conc-[0-9]+$'
            exec 9< "$group"
            id=$(identity /proc/self/fd/9)
            echo "$id" | grep -Eq '^[0-9]+:[1-9][0-9]*$'
            for i in $(seq 1 100); do
                if stat -Lc '%d:%i' /proc/"$runner"/fd/* 2>/dev/null | grep -qx "$id"; then break; fi
                sleep 0.01
            done
            stat -Lc '%d:%i' /proc/"$runner"/fd/* 2>/dev/null | grep -qx "$id"
            mkdir "$group/blocker"
            blocker=$(identity "$group/blocker") ;;
    esac
    code=0
    wait "$runner" || code=$?
    read -r finish rest < /proc/uptime
    if grep -Eq "$work|/sys/fs/cgroup|/bin/server|host_pid|payload|argv|READY|REQUEST|STOP|^OK$|^ERROR$|OK\\\\n|ERROR\\\\n" "$out" "$work/err"; then exit 1; fi
    # The nested policy can have its own status; the sorted outer status is last.
    status=$(sed -n 's/.*"status":"\([A-Z]*\)".*/\1/p' "$out")
    [ -n "$status" ]
    if [ "$mode" = good ]; then
        [ "$code" = 0 ]
        [ "$status" = PASS ]
        grep -q '"complete":true' "$out"
    else
        [ "$code" = 1 ]
        [ "$status" != PASS ]
    fi
    audit=$trial/audit.json
    grep -q '"verified":true' "$audit"
    tr '}' '\n' < "$audit" | grep '"property":"access.tcp"' | grep -q '"observed":"denied"'
    if grep -q 'access.peer' "$audit"; then exit 1; fi
    target=$(sed -n 's/.*"host_pid":\([0-9]*\).*/\1/p' "$audit")
    [ -n "$target" ] && [ ! -e "/proc/$target" ] || exit 1
    case $1 in
        interrupt)
            [ "$target" = "$pid" ]
            grep -q '"interrupted":true' "$out"
            awk -v a="$start" -v b="$finish" 'BEGIN {exit (b-a > 2)}'
            clean
            return ;;
        retained)
            [ "$target" = "$pid" ]
            [ "$status" = ERROR ]
            grep -q '"complete":false' "$out"
            grep -qx 'populated 0' "$group/cgroup.events"
            locator="{\"dev\":${id%:*},\"ino\":${id#*:},\"name\":\"$name\",\"verified\":true}"
            grep -Fq "\"recovery_required\":{\"cgroup\":$locator,\"resource\":\"cgroup\",\"trial_id\":\"0001\"}" "$out"
            grep -Fq "\"cgroup_recovery\":$locator" "$trial/result.json"
            [ ! -e "$trial/.branch" ]
            [ "$(identity "$group")" = "$id" ]
            [ "$(identity "$group/blocker")" = "$blocker" ]
            rmdir "$group/blocker"
            [ "$(identity "$group")" = "$(identity /proc/self/fd/9)" ]
            rmdir "$group"
            exec 9<&-
            clean
            return ;;
    esac
    clean
    grep -q '"samples":\[' "$trial/samples.json"
    grep -q '"client_role":"test_client"' "$out"
    if grep -q '"kind":"network"' "$trial/behavior.json"; then exit 1; fi
    tr '}' '\n' < "$out" > "$work/events"
    for pair in enforce:enforcement observe:observer execute:scenario check:checker cleanup:environment; do
        grep "\"stage\":\"${pair%:*}\"" "$work/events" | grep -q "\"source\":\"${pair#*:}\""
    done
    sed -n 's/.*"service":{\([^{}]*\)}.*/\1,/p' "$out" > "$work/fields"
    for key in ready requested response_valid waited stop_sent stopped; do
        grep -Eq "\"$key\":(true|false)," "$work/fields"
        if [ "$mode" = good ]; then field "$key" true; fi
    done
    case $mode in
        startup-failed|not-ready)
            for key in ready requested response_valid waited stop_sent stopped; do field "$key" false; done ;;
        invalid-reply|no-reply)
            field ready true
            field requested true
            field response_valid false ;;
        early-stop|ignore-stop|autonomous)
            field response_valid true
            field stopped false
            if [ "$mode" != early-stop ]; then field waited true; field stop_sent true; fi ;;
    esac
    case $mode in
        not-ready|no-reply|ignore-stop) awk -v a="$start" -v b="$finish" 'BEGIN {exit (b-a < 0.8 || b-a > 2.8)}' ;;
    esac
}
for mode in good startup-failed not-ready no-reply invalid-reply early-stop ignore-stop autonomous; do run_case "$mode"; done
run_case interrupt wait-ready
run_case recovered good
run_case retained wait-ready
run_case after-cleanup good
echo 'service: offline handshake, failures, interruption and explicit recovery: OK'
