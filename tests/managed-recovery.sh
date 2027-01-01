#!/bin/sh
# Trusted, disposable offline Linux guest only. Never delete from a reported name.
set -eu
terra=$1
work=$(mktemp -d)
trap 'if [ $? = 0 ]; then rm -rf "$work"; else echo "managed recovery diagnostics: $work" >&2; fi' EXIT
base=$work/base
reports=$work/reports
mkdir -m 700 "$reports"
mkdir -p "$base/bin" "$base/proc" "$base/input" "$base/out"
cp "$2" "$base/bin/busybox"
echo '+cpu +memory +pids' > /sys/fs/cgroup/cgroup.subtree_control
export TERA_MANAGED=$work/settings
cat > "$TERA_MANAGED" <<JSON
{"format_version":1,"base":"$base","reports":"$reports","programs":{"demo":"/bin/busybox"},
 "config":{"timeout_ms":5000,"limits":{"memory_bytes":67108864,"pids":32,"cpu_quota_us":50000},
 "access":{"read":["/input"],"write":["/out"],"execute":["/bin"]}},"network":{"external":false,"loopback":false}}
JSON
chmod 600 "$TERA_MANAGED"
identity() { stat -Lc '%d:%i' "$1"; }
for mode in unsealed blocked mixed replaced; do
    report=$reports/$mode
    out=$work/$mode
    branch=$report/0001/.branch
    [ -z "$(find /sys/fs/cgroup -type d -name 'conc-*')" ]
    "$terra" run --report "$report" -- demo sh -c 'echo ready; echo private-canary >&2; exec busybox sleep 2' > "$out" 2>> "$work/err" &
    runner=$!
    for i in $(seq 1 150); do
        [ ! -s "$report/0001/stdout" ] || break
        sleep 0.01
    done
    grep -qx ready "$report/0001/stdout"
    set -- /sys/fs/cgroup/conc-*
    [ "$#" = 1 ] && [ -d "$1" ] || exit 1
    group=$1
    name=${group##*/}
    echo "$name" | grep -Eq '^conc-[0-9]+$'
    grep -qx 'populated 1' "$group/cgroup.events"
    # Hold our own reference and observe the coordinator's pin before injection.
    exec 9< "$group"
    id=$(identity /proc/self/fd/9)
    for i in $(seq 1 100); do
        if stat -Lc '%d:%i' /proc/"$runner"/fd/* 2>/dev/null | grep -qx "$id"; then break; fi
        sleep 0.01
    done
    stat -Lc '%d:%i' /proc/"$runner"/fd/* 2>/dev/null | grep -qx "$id"
    resource=cgroup
    verified=true
    if [ "$mode" = replaced ]; then
        # Pause the coordinator while the supervisor removes the original.
        # Reuse the name before the coordinator checks its pinned identity.
        verified=false
        kill -STOP "$runner"
        for i in $(seq 1 300); do
            [ -d "$group" ] || break
            sleep 0.01
        done
        mkdir "$group"
        replacement=$(identity "$group")
        [ "$replacement" != "$id" ]
        kill -CONT "$runner"
    else
        mkdir "$group/blocker"
        blocker=$(identity "$group/blocker")
        # Refuse result publication and the final seal at the same time.
        # The recovery handle must still come from the in-memory pin.
        if [ "$mode" = unsealed ]; then mkdir "$report/0001/result.json"; fi
        if [ "$mode" = mixed ]; then
            echo preserve > "$branch/foreign"
            resource=branch
        fi
    fi
    code=0
    wait "$runner" || code=$?
    [ "$code" = 1 ]
    grep -q '"status":"ERROR"' "$out"
    grep -q '"complete":false' "$out"
    if grep -Eq "$work|/sys/fs/cgroup|private-|host_pid|\"policy\"" "$out" "$work/err"; then exit 1; fi
    if [ "$mode" = unsealed ]; then
        [ -d "$report/0001/result.json" ] && [ ! -e "$report/run-end.json" ] || exit 1
        grep -q '"error":"unverified_report"' "$out"
        if ! grep -q '"recovery_required"' "$out"; then echo 'managed recovery: missing locator on seal failure'; exit 1; fi
    else
        code=0
        "$terra" inspect "$report" > "$work/inspect" 2>> "$work/err" || code=$?
        [ "$code" = 1 ]
        grep -q '"missing":"cleanup_failed"' "$work/inspect"
    fi
    grep -qx 'populated 0' "$group/cgroup.events"
    if grep -q '"resource":"trial_resources"' "$out"; then echo 'managed recovery: generic trial_resources for retained cgroup' >&2; exit 1; fi
    locator="{\"dev\":${id%:*},\"ino\":${id#*:},\"name\":\"$name\",\"verified\":$verified}"
    grep -Fq "\"recovery_required\":{\"cgroup\":$locator,\"resource\":\"$resource\",\"trial_id\":\"0001\"}" "$out"
    if [ "$mode" != unsealed ]; then grep -Fq "\"cgroup_recovery\":$locator" "$report/0001/result.json"; fi
    if [ "$mode" = mixed ]; then
        grep -qx preserve "$branch/foreign"
        rm "$branch/foreign"
        "$terra" branch discard "$branch"
    fi
    [ ! -e "$branch" ]
    if [ "$mode" = replaced ]; then
        [ "$(identity "$group")" = "$replacement" ]
        rmdir "$group"
    else
        [ "$(identity "$group")" = "$id" ]
        [ "$(identity "$group/blocker")" = "$blocker" ]
        rmdir "$group/blocker"
        [ "$(identity "$group")" = "$(identity /proc/self/fd/9)" ]
        rmdir "$group"
    fi
    exec 9<&-
    [ -z "$(find /sys/fs/cgroup -type d -name 'conc-*')" ]
    echo "managed recovery: $mode: non-success, verified locator, explicit recovery: OK"
done
