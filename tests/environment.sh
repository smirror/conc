#!/bin/sh
set -eu
terra=$1
busybox=$2
work=$(mktemp -d)
trap 'if [ $? = 0 ]; then rm -rf "$work"; else echo "environment diagnostics: $work" >&2; fi' EXIT
base=$work/base
reports=$work/reports
mkdir -m 700 "$reports"
echo '+cpu +memory +pids' > /sys/fs/cgroup/cgroup.subtree_control

mkbase() {
    mkdir -p "$base/$1/proc" "$base/$1/bin" "$base/$1/input" "$base/$1/out"
    cp "$busybox" "$base/$1/bin/busybox"
    echo "$1" > "$base/$1/input/file"
}
mkbase v1
mkbase v2

sha256of() { sha256sum "$1" | cut -c1-64; }

bb_sha=$(sha256of "$base/v1/bin/busybox")
mksettings() {
    _ver=$1; _rpt=$2; _pids=$3
    _fsha=$(sha256of "$base/$_ver/input/file")
    printf '{"format_version":1,"base":"%s","reports":"%s","programs":{"demo":"/bin/busybox"},"config":{"timeout_ms":3000,"limits":{"memory_bytes":67108864,"pids":%s,"cpu_quota_us":50000},"access":{"read":["/input"],"write":["/out"],"execute":["/bin"]}},"network":{"external":false,"loopback":false},"pins":[{"path":"/bin/busybox","sha256":"%s"},{"path":"/input/file","sha256":"%s"}]}' \
        "$base/$_ver" "$_rpt" "$_pids" "$bb_sha" "$_fsha"
}

s1=$(mksettings v1 "$reports" 32)
s2=$(mksettings v2 "$reports" 32)
sb=$(mksettings v2 "$reports" 32)

printf '%s' "$s1" > "$work/v1.json"; chmod 600 "$work/v1.json"
printf '%s' "$s2" > "$work/v2.json"; chmod 600 "$work/v2.json"
printf '%s' "$sb" > "$work/beta.json"; chmod 600 "$work/beta.json"

s1_sha=$(sha256of "$work/v1.json")
s2_sha=$(sha256of "$work/v2.json")
sb_sha=$(sha256of "$work/beta.json")

mkregistry() {
    _a1cur=$1; _a2cur=$2
    printf '{"format_version":1,"ceilings":{"cpu_quota_us":50000,"memory_bytes":67108864,"pids":32,"timeout_ms":5000,"scratch_bytes":1048576},"environments":[{"name":"alpha","current":%s,"path":"%s","sha256":"%s"},{"name":"alpha","current":%s,"path":"%s","sha256":"%s"},{"name":"beta","current":true,"path":"%s","sha256":"%s"}]}' \
        "$_a1cur" "$work/v1.json" "$s1_sha" \
        "$_a2cur" "$work/v2.json" "$s2_sha" \
        "$work/beta.json" "$sb_sha"
}

registry=$work/registry.json
mkregistry true false > "$registry"
export TERA_ENVIRONMENTS=$registry

pass() {
    _env=$1; _ver=$2; _sha=$3
    "$terra" run --rm "$_env" demo sh -c \
      'test $# = 6 &&
       test "$1" = "$(busybox cat /input/file)" &&
       test -z "$2" &&
       test "$3" = "space here" &&
       test "$4" = "*" &&
       test "$5" = "--" &&
       test "$6" = "--flag"' \
      check "$_ver" '' 'space here' '*' -- --flag \
      > "$work/result"
    grep -q '"status":"PASS"' "$work/result"
    grep -q '"complete":true' "$work/result"
    grep -q "\"environment_name\":\"${_env%@*}\"" "$work/result"
    grep -q "\"environment_sha256\":\"$_sha\"" "$work/result"
}

fail() {
  _rc=0
  "$terra" run --report "$reports/rejected" "$@" \
    > "$work/refused" 2>&1 || _rc=$?
  test "$_rc" = 2
  test ! -e "$reports/rejected"
}

pass alpha v1 "$s1_sha"
pass beta v2 "$sb_sha"
pass "alpha@$s1_sha" v1 "$s1_sha"

mkregistry false true > "$registry"
pass alpha v2 "$s2_sha"
pass "alpha@$s1_sha" v1 "$s1_sha"

fail unknown demo
fail alpha unknownalias
fail "alpha@deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef" demo
mkregistry true true > "$registry"
fail alpha demo
mkregistry false true > "$registry"

_orig_registry=$(cat "$registry")
sed 's/"pids":32/"pids":1/' "$registry" > "$work/registry_low.json"
cp "$work/registry_low.json" "$registry"
fail alpha demo true
printf '%s' "$_orig_registry" > "$registry"

_orig_s2=$(cat "$work/v2.json")
printf '%s ' "$s2" > "$work/v2.json"
fail alpha demo
printf '%s' "$_orig_s2" > "$work/v2.json"

echo tampered > "$base/v2/input/file"
fail alpha demo

rm "$base/v2/input/file"
fail alpha demo
echo v2 > "$base/v2/input/file"

sed 's/,"pins":\[.*$/}/' "$work/v1.json" > "$work/v1_old.env"
export TERA_MANAGED="$work/v1_old.env"
"$terra" run -- demo sh -c 'test "$(busybox cat /input/file)" = v1' > "$work/result"
grep -q '"status":"PASS"' "$work/result"
"$terra" run --rm --behavior --report "$reports/named" alpha demo sh -c 'test "$(busybox cat /input/file)" = v2 && test -z "${TERA_MANAGED+x}${TERA_ENVIRONMENTS+x}"' > "$work/result"
grep -q '"status":"PASS"' "$work/result"
( cd "$base"; /terra run v1 -- /bin/busybox true )
fail --with-srt alpha demo sh -c true
chmod 777 "$registry"; fail alpha demo true; chmod 600 "$registry"; mkregistry true false > "$registry"
cp "$TERA_MANAGED" "$work/beta.json"
sb_sha=$(sha256of "$work/beta.json")
mkregistry false true > "$registry"
fail beta demo true

test -z "$(find "$work" -name .branch)"
test -z "$(find /sys/fs/cgroup -maxdepth 1 -name 'conc-*' 2>/dev/null)"
echo 'environment: OK'
