#!/bin/sh
# Dedicated disposable guest. Report only bounded verdicts, never request or reply data.
set -eu
umask 077
[ "$1" = /terra ] && [ -r /stage ] || exit 1
grep -q ' /tmp tmpfs ' /proc/mounts
for dev in /sys/class/net/*; do [ ! -e "$dev/device" ]; done
[ -z "$(ip route)" ] && [ -z "$(ip -6 route | grep -v ' dev lo ')" ] || exit 1
work=$(mktemp -d /tmp/gguf.XXXXXX)
exec 2> "$work/err"
reports=$work/reports
mkdir "$reports"
export TERA_MANAGED=$work/settings
echo '+cpu +memory +pids' > /sys/fs/cgroup/cgroup.subtree_control
phase=setup
trap 'if [ $? != 0 ]; then echo "gguf: failed during $phase"; fi' EXIT

clean() {
    [ -z "$(find /sys/fs/cgroup -type d -name 'conc-*')" ]
    [ -z "$(find "$work" -name .branch)" ]
    if grep -Fq "$work/" /proc/self/mountinfo || grep -qx llama-server /proc/[0-9]*/comm; then exit 1; fi
}

pair() {
    phase=staging
    base=$work/base-$1-$2
    cp -R "/engine-$1" "$base"
    chmod 755 "$base"
    mkdir -m 755 "$base/proc" "$base/input" "$base/out"
    cp "/gguf-$2" "$base/input/model.bin"
    printf '%s' '{"prompt":"The color of a clear sky is","n_predict":3,"temperature":0,"seed":17,"stream":false,"cache_prompt":false}' > "$base/input/request.json"
    chmod 444 "$base/input/model.bin" "$base/input/request.json"
    request=$(sha256sum "$base/input/request.json" | cut -d ' ' -f1)
    model=$(sha256sum "$base/input/model.bin" | cut -d ' ' -f1)
    sed '$d' "/engine-$1.pins" > "$work/list"
    cat > "$TERA_MANAGED" <<JSON
{"format_version":1,"base":"$base","reports":"$reports","programs":{"serve":"/bin/llama-server"},
 "pins":$(cat "$work/list"),{"path":"/input/model.bin","sha256":"$model"},{"path":"/input/request.json","sha256":"$request"}],
 "network":{"external":false,"loopback":true},
 "config":{"timeout_ms":10000,"limits":{"memory_bytes":402653184,"pids":24,"cpu_quota_us":100000},
 "access":{"read":["/input"],"write":["/out"],"execute":["/bin","/lib","/usr/lib"],"listen":18084},
 "exchange":{"path":"/completion","ready_path":"/health","require_open":"/input/model.bin","post_sha256":"$request",
 "assertions":[{"kind":"integer","field":"tokens_predicted","min":1,"max":3},{"kind":"integer","field":"tokens_evaluated","min":1,"max":128},{"kind":"nonempty","field":"content"},{"kind":"equal","field":"stop","value":true}]}}}
JSON
}

status() { sed -n 's/.*"status":"\([A-Z]*\)".*/\1/p' "$1"; }

run_case() {
    phase=$1
    shift
    report=$reports/$phase
    trial=$report/0001
    out=$work/$phase.json
    clean
    code=0
    /terra run --scenario offline-http --report "$report" -- "$@" -m /input/model.bin --host 127.0.0.1 --port 18084 \
        --threads 1 --threads-batch 1 --threads-http 1 --parallel 1 --ctx-size 256 --batch-size 64 --ubatch-size 64 \
        --n-gpu-layers 0 --no-warmup --no-webui --log-disable > "$out" || code=$?
    echo "gguf: $phase exit=$code"
    clean
    case $phase in
        denied) [ "$code" = 1 ]; [ "$(status "$out")" = FAIL ]; grep -q '"observed_network_denials":1' "$out" ;;
        gap) [ "$code" = 1 ]; [ "$(status "$out")" = UNKNOWN ]; grep -q '"behavior_coverage":"partial"' "$out" ;;
        *) [ "$code" = 0 ]; [ "$(status "$out")" = PASS ]; grep -q '"observed_network_denials":0' "$out" ;;
    esac
    if [ "$phase" != gap ]; then grep -q '"behavior_coverage":"complete"' "$out"; fi
    grep -q '"model_open_observed":true' "$out"
    grep -q '"bind_observed":true' "$out"
    grep -q '"client_role":"test_client"' "$out"
    for key in ready requested response_valid waited stop_sent stopped; do grep -q "\"$key\":true" "$out"; done
    grep -q '"descendants":false' "$out"
    grep -q '"verified":true' "$trial/audit.json"
    grep -q '"exit":137,' "$trial/result.json"
    target=$(sed -n 's/.*"host_pid":\([0-9]*\).*/\1/p' "$trial/audit.json")
    [ -n "$target" ] && [ ! -e "/proc/$target" ] || exit 1
    [ ! -s "$trial/stdout" ] && [ ! -s "$trial/stderr" ] || exit 1
    tr '}' '\n' < "$trial/behavior.json" > "$work/events"
    grep '"action":"bind"' "$work/events" | grep '"address":"127.0.0.1"' | grep '"port":18084,' | grep -q '"outcome":"ok"'
    if [ "$phase" = denied ]; then
        grep '"action":"connect"' "$work/events" | grep '"port":18085,' | grep -q '"outcome":"denied"'
    elif grep -q '"action":"connect"' "$work/events"; then exit 1; fi
    if grep -Erq 'clear sky|"prompt"|HTTP/1|POST /|Content-Length:|"pins":' "$out" "$report"; then exit 1; fi
}

refuse() {
    phase=$1
    code=0
    TERA_MANAGED=${2:-$TERA_MANAGED} /terra run --scenario offline-http --report "$reports/$1" -- serve > "$work/refusal" || code=$?
    echo "gguf: $phase exit=$code"
    [ "$code" = 2 ] && [ ! -s "$work/refusal" ] && [ ! -e "$reports/$1" ] || exit 1
    clean
}

pair a a
mv "$base/input/model.bin" "$work/saved"
refuse absent
mv "$work/saved" "$base/input/model.bin"
sed "s/$model/$request/" "$TERA_MANAGED" > "$work/mismatch"
refuse wrong-hash "$work/mismatch"
sed "s/post_sha256\":\"$request/post_sha256\":\"$model/" "$TERA_MANAGED" > "$work/mismatch"
refuse wrong-request "$work/mismatch"
touch "$base/input/unregistered"
refuse extra
mv "$base/input/unregistered" "$work/extra"
sed 's/"pins":/"other":/' "$TERA_MANAGED" > "$work/mismatch"
refuse unknown-key "$work/mismatch"
ln -s model.bin "$base/input/alias"
refuse alias
mv "$base/input/alias" "$work/alias"
run_case first serve
run_case repeat serve
pair a b
run_case model serve
pair b a
run_case engine serve

# Separate synthetic prefix, not a claim about a server-initiated connection.
cp /control "$base/bin/control"
chmod 555 "$base/bin/control"
control=$(sha256sum "$base/bin/control" | cut -d ' ' -f1)
sed -e 's@"serve":"/bin/llama-server"@"control":"/bin/control"@' \
    -e "s@\"pins\":\\[@\"pins\":[{\"path\":\"/bin/control\",\"sha256\":\"$control\"},@" "$TERA_MANAGED" > "$work/controls"
export TERA_MANAGED=$work/controls
run_case denied control denied
run_case gap control gap

# Remove access to the settings and all bases before reading sealed evidence.
phase=offline
mkdir "$work/offline"
mv "$work"/base-* "$work/settings" "$work/controls" "$work/offline/"
unset TERA_MANAGED
snapshot() { find "$reports" -type f -exec sha256sum {} \; | sort; }
snapshot > "$work/before"
for case in first repeat model engine denied gap; do
    phase=saved-$case
    code=0
    /terra check "$reports/$case" > "$work/check" || code=$?
    echo "gguf: $phase exit=$code $(status "$work/check")"
    case $case in
        denied) [ "$code" = 1 ]; [ "$(status "$work/check")" = FAIL ]; grep -q '"observed_network_denials":1' "$work/check" ;;
        gap) [ "$code" = 1 ]; [ "$(status "$work/check")" = UNKNOWN ] ;;
        *) [ "$code" = 0 ]; [ "$(status "$work/check")" = PASS ] ;;
    esac
    grep -q '"model_open_observed":true' "$work/check"
    grep -q '"stopped":true' "$work/check"
done
compare() {
    phase=compare-$1
    code=0
    view=$work/view
    /terra scenario compare --behavior "$reports/first" "$reports/$1" > "$view" || code=$?
    echo "gguf: $phase exit=$code $(grep -Eo '\"(status|fields|changed|observed_denials_after)\":(\"[a-z_]+\"|\[[a-z_,\"]*\]|true|false|[0-9]+)' "$view" | tr '\n' ' ')"
    [ "$code" = 1 ]
    grep -Fq "\"status\":\"$2\"" "$view"
    if [ "$2" != unknown ]; then grep -Fq '"persistent_violations":[{' "$view"; fi
}
compare repeat persistent_violation
grep -Fq '"fields":[]' "$view"
compare model environment_changed
grep -Fq '"fields":["model"]' "$view"
compare engine environment_changed
grep -Fq '"fields":["application","inputs"]' "$view"
grep -Fq '"changed":true' "$view"
compare denied environment_changed
grep -Fq '"new_violations":[{' "$view"
grep -Fq '"action":"connect"' "$view"
compare gap unknown
grep -Fq '"after_coverage":"partial"' "$view"
snapshot > "$work/after"
cmp -s "$work/before" "$work/after"
clean
echo 'gguf: OK'
