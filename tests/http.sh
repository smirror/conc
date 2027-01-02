#!/bin/sh
# Disposable offline guest only. Keep target output and private evidence off the console.
set -eu
[ "$1" = /terra ] && [ -x /http-busybox ] && [ -r /stage ] || exit 1
umask 077
grep -q ' /tmp tmpfs ' /proc/mounts
for dev in /sys/class/net/*; do [ ! -e "$dev/device" ]; done
[ -z "$(ip route)" ] && [ -z "$(ip -6 route | grep -v ' dev lo ')" ] || exit 1
terra=$1
work=$(mktemp -d)
# All reports remain on the disposable guest tmpfs only.
exec 2> "$work/err"
base=$work/base
reports=$work/reports
mkdir -m 700 "$reports"
mkdir -p "$base/bin" "$base/proc" "$base/input" "$base/out"
cp /http-busybox "$base/bin/busybox"
chmod 555 "$base/bin/busybox"
ln -s busybox "$base/bin/sleep"
index=$base/input/index.html
printf 'ok\n' > "$index"
chmod 444 "$index"
echo '+cpu +memory +pids' > /sys/fs/cgroup/cgroup.subtree_control
export TERA_MANAGED=$work/settings
settings() {
    cat > "$TERA_MANAGED" <<JSON
{"format_version":1,"base":"$base","reports":"$reports","programs":{"demo":"/bin/busybox"},
 "config":{"timeout_ms":2500,"limits":{"memory_bytes":67108864,"pids":12,"cpu_quota_us":100000},
 "access":{"read":["/input"],"write":["/out"],"execute":["/bin"]$2}},
 "network":{"external":false,"loopback":$1}}
JSON
    chmod 600 "$TERA_MANAGED"
}
clean() {
    [ -z "$(find /sys/fs/cgroup -type d -name 'conc-*')" ]
    [ -z "$(find "$work" -name .branch)" ]
    if grep -Fq "$work/" /proc/self/mountinfo; then exit 1; fi
    if grep -Exq 'sleep|httpd' /proc/[0-9]*/comm 2>/dev/null; then exit 1; fi
    # BusyBox may retain its own comm. Only the target root has this link.
    for link in /proc/[0-9]*/root/bin/sleep; do [ ! -L "$link" ]; done
}
# Wait for the target applet, not just the launcher in the new cgroup.
live_sleep() {
    for i in $(seq 1 100); do
        set -- /sys/fs/cgroup/conc-*
        if [ "$#" = 1 ] && [ -d "$1" ] && read -r pid < "$1/cgroup.procs" &&
            tr '\000' ' ' < "/proc/$pid/cmdline" | grep -Eq 'busybox sleep 8 $'; then
            return
        fi
        sleep 0.01
    done
    exit 1
}
# Match fields on one event regardless of key order.
event() {
    awk -v fields="$*" 'BEGIN { n=split(fields,f," ") }
        { for(i=1;i<=n && index($0 ",",f[i] ",");i++); if(i>n) found=1 }
        END { exit !found }' "$work/events"
}
field() { grep -q "\"$1\":$2," "$work/fields"; }
private() {
    if grep -Eq "$work|/sys/fs/cgroup|/bin/busybox|/input|host_pid|argv|payload|GET /|HTTP/1|private-reply|^ok$|ok\\\\n" "$@"; then exit 1; fi
}
run_case() {
    phase=$1
    shift
    echo "http: $phase"
    clean
    report=$reports/$phase
    trial=$report/0001
    out=$work/$phase.json
    if [ "$phase" = socket ]; then set -- --behavior --report "$report" -- demo "$@"
    else set -- --scenario offline-http --report "$report" -- demo "$@"; fi
    read -r start rest < /proc/uptime
    "$terra" run "$@" > "$out" 2> "$work/stderr" &
    runner=$!
    if [ "$phase" = interrupt ]; then
        live_sleep
        kill -TERM "$runner"
    fi
    code=0
    wait "$runner" || code=$?
    read -r finish rest < /proc/uptime
    clean
    private "$out" "$work/stderr"
    echo "http: $phase exit=$code"
    if [ "$phase" = refused ]; then
        [ "$code" = 2 ]
        [ ! -s "$out" ]
        [ ! -e "$report" ]
        return
    fi
    # The sorted outer status follows the nested policy status.
    status=$(sed -n 's/.*"status":"\([A-Z]*\)".*/\1/p' "$out")
    [ -n "$status" ]
    case $phase in
        good|rerun) [ "$code" = 0 ]; [ "$status" = PASS ] ;;
        *) [ "$code" = 1 ]; [ "$status" != PASS ] ;;
    esac
    audit=$trial/audit.json
    grep -q '"verified":true' "$audit"
    target=$(sed -n 's/.*"host_pid":\([0-9]*\).*/\1/p' "$audit")
    [ -n "$target" ] && [ ! -e "/proc/$target" ] || exit 1
    if [ "$phase" != socket ]; then
        tr '}' '\n' < "$audit" | grep -F '"property":"access.listen"' | grep -q '"observed":"18080"'
    fi
    if [ "$phase" = interrupt ]; then
        [ "$target" = "$pid" ]
        grep -q '"interrupted":true' "$out"
        awk -v a="$start" -v b="$finish" 'BEGIN {exit (b-a > 2)}'
        return
    fi
    private "$trial/behavior.json"
    tr '}' '\n' < "$trial/behavior.json" > "$work/events"
    event '"kind":"exec" "actor":1'
    if grep -q '"action":"connect"' "$work/events"; then exit 1; fi
    if [ "$phase" = socket ]; then
        event '"kind":"network" "actor":1 "action":"socket" "family":"ipv4" "protocol":"tcp" "outcome":"denied" "basis":"socket_filter"'
        return
    fi
    grep -q '"client_role":"test_client"' "$out"
    case $phase in
        wrong-port|wrong-response|timeout|descendant)
            rc=0
            "$terra" check "$report" --profile lifecycle > "$work/recheck" || rc=$?
            [ "$rc" = 1 ]
            grep -q '"status":"FAIL"' "$work/recheck" ;;
    esac
    sed -n 's/.*"service":{\([^{}]*\)}.*/\1,/p' "$out" > "$work/fields"
    bind='"kind":"network" "actor":1 "action":"bind" "family":"ipv4" "protocol":"tcp" "address":"127.0.0.1"'
    case $phase in
        wrong-port)
            event "$bind" '"port":18081 "outcome":"denied" "basis":"tcp_bind"'
            field ready false
            field requested false ;;
        timeout)
            field ready false
            field requested false
            grep -q '"timed_out":true' "$trial/execution.json"
            grep -q '"exit":124,' "$trial/result.json"
            awk -v a="$start" -v b="$finish" 'BEGIN {exit (b-a < 0.3 || b-a > 4)}' ;;
        *)
            event "$bind" '"port":18080 "outcome":"ok"'
            field ready true
            field requested true
            if [ "$phase" = wrong-response ]; then field response_valid false; return; fi
            field response_valid true
            if [ "$phase" = descendant ]; then
                field descendants true
                event '"kind":"spawn" "actor":1 "child":2'
                event '"kind":"exit" "actor":2 "signal":9'
                # Distinguish the shell's background child from httpd workers.
                awk '/"kind":"spawn"/ {spawned=1}
                     /"kind":"exec"/ && /"actor":1(,|$)/ && spawned {found=1}
                     END {exit !found}' "$work/events"
                awk -v a="$start" -v b="$finish" 'BEGIN {exit (b-a >= 8)}'
                return
            fi
            for key in waited stop_sent stopped; do field "$key" true; done
            grep -q '"complete":true' "$out"
            grep -q '"behavior_coverage":"complete"' "$out"
            event '"kind":"exit" "actor":1 "signal":9'
            grep -q '"exit":137,' "$trial/result.json"
            "$terra" check "$report" > "$work/check" 2> "$work/stderr"
            private "$work/check" "$work/stderr"
            grep -q '"status":"PASS"' "$work/check"
            grep -q '"bind_observed":true' "$work/check"
            rc=0
            "$terra" check "$report" --profile strict > "$work/strict" || rc=$?
            [ "$rc" = 1 ]
            sed 's/\[{[^]]*}\]/[]/g' "$work/strict" | tr '}' '\n' | grep '"check":"exit-zero"' | grep -q '"status":"FAIL"'
            clean ;;
    esac
}
set -- httpd -f -p 127.0.0.1:18080 -h /input
settings true ',"listen":18080'
run_case good "$@"
run_case wrong-port httpd -f -p 127.0.0.1:18081 -h /input
settings false ''
run_case socket "$@"
run_case refused "$@"
settings true ',"listen":18080'
printf 'private-reply\n' > "$index"
run_case wrong-response "$@"
printf 'ok\n' > "$index"
run_case timeout sleep 8
run_case interrupt sleep 8
# The non-interactive shell opens /dev/null for asynchronous commands.
# Use an empty, read-only regular file in this control; no host device.
mkdir "$base/dev"
: > "$base/dev/null"
chmod 444 "$base/dev/null"
sed -i 's@"read":\["/input"\]@"read":["/input","/dev"]@' "$TERA_MANAGED"
run_case descendant sh -c '/bin/busybox sleep 8 & exec /bin/busybox httpd -f -p 127.0.0.1:18080 -h /input'
settings true ',"listen":18080'
run_case rerun "$@"
echo 'http: OK'
