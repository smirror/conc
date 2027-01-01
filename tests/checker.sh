#!/bin/sh
# Disposable Linux guest only. The report and the checker have separate roots.
set -eu
terra=$1
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
base=$work/base
report=$work/report
mkdir -p "$base/bin" "$base/proc"
cp "$2" "$base/bin/busybox"
cp "$2" "$work/busybox"
echo '+cpu +memory +pids' > /sys/fs/cgroup/cgroup.subtree_control
cat > "$work/suite" <<'JSON'
{"count":1,"parallel":1,"cases":[{"command":["/bin/busybox","echo","private-report-text"],"config":{"timeout_ms":3000},"expect":{"exit":0}}]}
JSON
"$terra" scenario test "$base" "$work/suite" "$report" > /dev/null
fingerprint() {
    find "$report" | sort
    find "$report" -type f -exec sha256sum {} \; | sort
}
fingerprint > "$work/before"
program=$work/program
spec=$work/spec
hash() { sha256sum "$1" | cut -d ' ' -f 1; }
pin() {
    chmod 700 "$program"
    cat > "$spec" <<JSON
{"version":7,"program":"$program","sha256":"$(hash "$program")","busybox_sha256":"$(hash "$work/busybox")"}
JSON
}
check() {
    want=$1; shift
    code=0
    "$@" "$terra" check "$report" --plugin "$spec" > "$work/out" 2> "$work/err" || code=$?
    case $want in
        PASS) [ "$code" = 0 ];;
        *) [ "$code" = 1 ];;
    esac
    if [ "$want" = ERROR ]; then
        grep -Fq '"check":"plugin","status":"ERROR"' "$work/out"
    else
        grep -Fq '"check":"plugin","evidence":[4],"status":"'"$want"'","version":7' "$work/out"
    fi
    if grep -Eq "private-|$work" "$work/out" "$work/err"; then exit 1; fi
    [ -z "$(find /tmp /sys/fs/cgroup -name 'tera-check-*')" ]
    if grep -Fq 'tera-check-' /proc/self/mountinfo; then exit 1; fi
}
cat > "$work/start" <<'SH'
#!/bin/busybox sh
set -eu
IFS= read -r input
case $input in *private-*|*stdout*|*command*|*path*) exit 1;; esac
case $input in *'"stage":"execute"'*) ;; *) exit 1;; esac
id=$(echo "$input" | busybox sed -n 's/.*"run_id":"\([0-9a-f]*\)".*/\1/p')
[ "${#id}" = 32 ]
echo private-diagnostic >&2
SH
# Only this trusted fixture script, never bytes from the report, is executable.
cat > "$work/probe" <<'SH'
[ "$$" = 1 ]
[ ! -e /tmp ] && [ ! -e /sys ] || exit 1
if (echo bad > /bin/new); then exit 1; fi
if busybox chmod 777 /bin/checker; then exit 1; fi
if busybox wget -O - http://127.0.0.1:8080/; then exit 1; fi
SH
make_checker() {
    cat "$work/start" > "$program"
    if [ "$1" = PASS ]; then cat "$work/probe" >> "$program"; fi
    cat >> "$program" <<SH
printf '{"version":7,"run_id":"%s","status":"$1","evidence":[$2]}\\n' "\$id"
SH
    pin
}
make_checker PASS 4
check PASS
# Verify the controls on a running checker, not just its requested config.
echo 'busybox sleep 0.5' >> "$program"
pin
check PASS &
checking=$!
observed=no
for i in $(seq 1 100); do
    for leaf in /sys/fs/cgroup/tera-check-*/conc-*; do
        [ -r "$leaf/cgroup.procs" ] || continue
        pid=$(head -1 "$leaf/cgroup.procs")
        [ -n "$pid" ] || continue
        [ "$(readlink "/proc/$pid/ns/net")" != "$(readlink /proc/self/ns/net)" ] || continue
        [ "$(cat "$leaf/cpu.max")" = '50000 100000' ]
        [ "$(cat "$leaf/memory.max")" = 67108864 ]
        [ "$(cat "$leaf/pids.max")" = 8 ]
        # Some kernels omit even the header for an empty route table.
        routes=$(cat "/proc/$pid/net/route")
        [ -z "$(printf '%s\n' "$routes" | grep -v '^Iface' || :)" ]
        observed=yes
        break 2
    done
    sleep 0.01
done
wait "$checking"
[ "$observed" = yes ]
echo 'checker: observed CPU, memory, PID limits and separate network namespace without routes'
# Hide cgroup v2 only from this coordinator. No fallback to direct execution.
check ERROR unshare -m sh -ec 'mount --make-rprivate /; mount -t tmpfs tmpfs /sys/fs/cgroup; exec "$@"' sh
chmod 666 "$spec"
check ERROR
chmod 600 "$spec"
sed -i 's/"version":7/"version":7,"version":7/' "$spec"
check ERROR
pin
echo '# pin mismatch' >> "$program"
check ERROR
make_checker FAIL 4
check FAIL
make_checker UNKNOWN 4
check UNKNOWN
make_checker private-invalid 4
check ERROR
make_checker PASS 9999
check ERROR
make_checker PASS 4,4
check ERROR
make_checker PASS 4
sed -i 's/"version":7/"version":8/' "$spec"
check ERROR
sed -i 's/"version":7/"version":7,"version":7/' "$program"
pin
check ERROR
make_checker PASS 4
sed -i 's/"run_id":"%s"/"run_id":"wrong-%s"/' "$program"
pin
check ERROR
for extra in 'echo private-malformed' 'exit 9' 'printf "%20000s" x' 'while :; do :; done'; do
    make_checker PASS 4
    echo "$extra" >> "$program"
    pin
    check ERROR
done
make_checker PASS 4
check PASS
fingerprint > "$work/after"
cmp "$work/before" "$work/after"
echo 'pinned checker, isolation, invalid verdicts, timeout recovery, unchanged report: OK'
