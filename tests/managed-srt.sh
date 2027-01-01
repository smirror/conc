#!/bin/sh
# Explicit real-SRT suite; the separate offline fixture must be staged.
set -eu
terra=$1
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
base=$work/base
mkdir -m 700 "$work/reports"
mkdir -p "$base/bin" "$base/proc" "$base/etc" "$base/tmp" "$base/dev"
cp "$2" "$base/bin/busybox"
# Node opens /dev/null when spawning its dependency checks. This device
# belongs to the disposable guest, never a host mount.
mknod "$base/dev/null" c 1 3
chmod 666 "$base/dev/null"
for name in sh which true false env cat id; do ln -s busybox "$base/bin/$name"; done
echo '+cpu +memory +pids' > /sys/fs/cgroup/cgroup.subtree_control
export TERA_MANAGED=$work/settings
cat >"$TERA_MANAGED" <<JSON
{"format_version":1,"base":"$base","reports":"$work/reports","programs":{"demo":"/bin/busybox"},
"network":{"external":false,"loopback":false},"config":{"timeout_ms":15000,
"limits":{"memory_bytes":268435456,"pids":64,"cpu_quota_us":100000},
"access":{"read":["/etc"],"write":["/tmp","/dev"],"execute":["/bin","/usr","/lib","/opt"]}}}
JSON
chmod 600 "$TERA_MANAGED"
cat > "$base/etc/tera-srt.json" <<'JSON'
{"network":{"allowedDomains":[],"deniedDomains":["*"],"strictAllowlist":true},"filesystem":{"denyRead":[],"allowWrite":["/tmp"],"denyWrite":[]}}
JSON
if "$terra" run --with-srt --report "$work/reports/missing" -- demo echo forbidden > "$work/out" 2> "$work/error"; then exit 1; fi
[ ! -e "$work/reports/missing" ]
[ -x /srt/usr/bin/srt ]
cp -R /srt/. "$base/"
cat > "$base/etc/deps.cjs" <<'JS'
const {spawnSync}=require('node:child_process');
try {
  require('node:fs').openSync('/dev/null','r');
  process.exit(1);
} catch (e) {
  if (e.code !== 'EACCES') process.exit(1);
}
for (const name of ['rg','bwrap','socat']) {
  const r=spawnSync('which',[name],{encoding:'utf8',stdio:['ignore','pipe','ignore'],timeout:1000});
  // The guest tools exist, but the child-process API used by SRT cannot
  // redirect via /dev/null on this nodev overlay. A change needs re-testing.
  if (r.error?.code !== 'EACCES') process.exit(1);
  console.log(name, r.error.code);
}
JS
"$terra" run --report "$work/reports/tools" -- demo sh -ec 'which rg socat bwrap; rg --version; socat -V; bwrap --version' > "$work/tools"
echo 'SRT: guest can find and run rg, socat and bwrap: OK'
# Exercise the runtime's own Node child-process lookup, not just shell PATH.
"$terra" run --report "$work/reports/node" -- demo sh -ec 'exec /usr/bin/node /etc/deps.cjs' > "$work/node"
for name in rg socat bwrap; do grep -qx "$name EACCES" "$work/reports/node/0001/stdout"; done
echo 'SRT: Node dependency lookup denied (EACCES), nodev retained'
# Positive control: the actual distribution can initialize its CLI inside
# the same restricted container. No guest path is fetched at run time.
sed 's@"demo":"/bin/busybox"@"demo":"/usr/bin/srt"@' "$TERA_MANAGED" > "$work/cli"
TERA_MANAGED=$work/cli "$terra" run --report "$work/reports/version" -- demo --help > "$work/version" || exit 1
grep -q -- '--settings' "$work/reports/version/0001/stdout"
echo 'SRT: actual CLI help inside managed container: OK'
probe=$work/reports/probe
code=0
"$terra" run --with-srt --report "$probe" -- demo echo forbidden > "$work/result" || code=$?
[ "$code" = 1 ]
grep -q '"target_started":false' "$work/result"
grep -q '"srt":"probe_failed"' "$work/result"
grep -q 'Sandbox dependencies not available' "$probe/0001/stderr"
grep -q '"exit":1,.*"stage":"stop"' "$work/result"
grep -q '"verified":true' "$probe/0001/audit.json"
[ -f "$probe/0001/execution.json" ]
[ ! -e "$probe/0001/.branch" ]
if grep -q 'forbidden' "$probe/0001/stdout" "$probe/0001/case.json"; then exit 1; fi
[ -z "$(find /sys/fs/cgroup -name 'conc-*')" ]
echo 'SRT: requested real preflight, target withheld and cleanup verified'
