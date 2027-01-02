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
export TERA_MANAGED=$work/settings
settings() {
    cat > "$TERA_MANAGED" <<JSON
{"format_version":1,"base":"$base","reports":"$reports","programs":{"web":"/bin/darkhttpd"},
 "config":{"timeout_ms":2500,"limits":{"memory_bytes":67108864,"pids":12,"cpu_quota_us":100000},
 "access":{"read":["/input"],"write":["/out"],"execute":["/bin","/lib"],"listen":18082},
 "exchange":{"path":"$1","response_sha256":"$2"${3-}}},
 "network":{"external":false,"loopback":true}}
JSON
    chmod 600 "$TERA_MANAGED"
}
clean() {
    [ -z "$(find /sys/fs/cgroup -type d -name 'conc-*')" ]
    [ -z "$(find "$work" -name .branch)" ]
    if grep -Fq "$work/" /proc/self/mountinfo; then exit 1; fi
    if grep -xq darkhttpd /proc/[0-9]*/comm 2>/dev/null; then exit 1; fi
}
private() {
    if grep -Eiq 'resident-private-body|GET /|HTTP/1|Connection:|Content-Length:|Content-Type:|Server:' "$@"; then exit 1; fi
}
status() { sed -n 's/.*"status":"\([A-Z]*\)".*/\1/p' "$1"; }
field() { grep -q "\"$1\":$2," "$work/fields"; }
run_case() {
    phase=$1
    shift
    echo "resident: $phase"
    clean
    settings "$@"
    report=$reports/$phase
    trial=$report/0001
    out=$work/run
    code=0
    "$terra" run --scenario offline-http --report "$report" -- web /input \
        --addr 127.0.0.1 --port 18082 --no-listing > "$out" 2> "$work/stderr" || code=$?
    clean
    echo "resident: $phase exit=$code"
    private "$out" "$work/stderr"
    case $phase in
        good) [ "$code" = 0 ]; [ "$(status "$out")" = PASS ] ;;
        wrong-digest)
            [ "$code" = 1 ]
            verdict=$(status "$out")
            [ -n "$verdict" ] && [ "$verdict" != PASS ] || exit 1 ;;
        *)
            [ "$code" = 2 ]
            [ ! -s "$out" ]
            [ ! -e "$report" ]
            return ;;
    esac
    grep -q '"verified":true' "$trial/audit.json"
    target=$(sed -n 's/.*"host_pid":\([0-9]*\).*/\1/p' "$trial/audit.json")
    [ -n "$target" ] && [ ! -e "/proc/$target" ] || exit 1
    private "$trial/behavior.json"
    tr '}' '\n' < "$trial/behavior.json" > "$work/events"
    grep '"action":"bind"' "$work/events" | grep '"address":"127.0.0.1"' | grep '"port":18082,' | grep -q '"outcome":"ok"'
    if grep -q '"action":"connect"' "$work/events"; then exit 1; fi
    grep -q '"client_role":"test_client"' "$out"
    sed -n 's/.*"service":{\([^{}]*\)}.*/\1,/p' "$out" > "$work/fields"
    field ready true
    field requested true
    if [ "$phase" = wrong-digest ]; then field response_valid false; return; fi
    for key in response_valid waited stop_sent stopped; do field "$key" true; done
    field descendants false
    grep -q '"behavior_coverage":"complete"' "$out"
    grep '"kind":"exit"' "$work/events" | grep '"actor":1,' | grep -Eq '"signal":9(,|$)'
    grep -q '"exit":137,' "$trial/result.json"
}
run_case relative probe.txt "$digest"
run_case traversal /../probe.txt "$digest"
run_case query '/probe.txt?x=1' "$digest"
run_case unknown /probe.txt "$digest" ',"method":"GET"'
run_case wrong-digest /probe.txt "$wrong"
run_case good /probe.txt "$digest"

# Recheck from the reports alone, without settings, executable or served file.
mv "$TERA_MANAGED" "$work/offline-settings"
unset TERA_MANAGED
mv "$base" "$work/offline-base"
"$terra" check "$reports/good" > "$work/check" 2> "$work/stderr"
private "$work/check" "$work/stderr"
[ "$(status "$work/check")" = PASS ]
grep -q '"bind_observed":true' "$work/check"
code=0
"$terra" check "$reports/wrong-digest" --profile lifecycle > "$work/check" 2> "$work/stderr" || code=$?
private "$work/check" "$work/stderr"
[ "$code" = 1 ]
[ "$(status "$work/check")" = FAIL ]
clean
echo 'resident: OK'
