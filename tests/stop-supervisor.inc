# Observe the CLI's only child and its workload from the guest PID namespace.
stop_supervisor() (
    supervisor=$(awk 'NF == 1 {print $1}' "/proc/$runner/task/$runner/children")
    [ -n "$supervisor" ]
    workload=$(awk 'NF == 1 {print $1}' "/proc/$supervisor/task/$supervisor/children")
    [ -n "$workload" ]
    trap 'kill -KILL "$workload" "$supervisor" "$runner" 2>/dev/null || :' EXIT
    stop() {
        kill -STOP "$1"
        i=0
        until grep -q '^State:.*T (stopped)' "/proc/$1/status"; do
            i=$((i + 1)); [ "$i" -lt 50 ] || exit 1
            sleep 0.01
        done
    }
    # Confirm STOP before the CLI can react; queue cancellation only on replay.
    stop "$runner"
    read -r start rest </proc/uptime
    stop "$supervisor"
    if [ "$1" = replay ]; then kill -INT "$runner"; fi
    kill -CONT "$runner"
    # Allow scheduling margin over the one-second budget; never wait forever.
    while [ -d "/proc/$runner" ] && ! grep -q '^State:.*Z' "/proc/$runner/status" 2>/dev/null; do
        awk -v start="$start" '$1 - start > 3 {exit 1}' /proc/uptime || exit 1
        sleep 0.05
    done
    [ ! -d "/proc/$supervisor" ]
    [ ! -d "/proc/$workload" ]
    trap - EXIT
    awk -v start="$start" -v mode="$1" '{d=$1-start; print mode ": stopped supervisor and workload reaped in " d "s"; if (d>3) exit 1}' /proc/uptime
)
