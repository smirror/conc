#!/bin/sh
set -eu
conc=$1
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root=$work/root
mkdir -p "$root/bin" "$root/proc" "$root/input" "$root/out" "$root/private"
chmod 755 "$work"
cp "$2" "$root/bin/busybox"
echo source > "$root/input/file"
echo hidden > "$root/private/file"
# All three directories are writable by nobody under DAC. Denials below have to
# come from the runtime, not from the permissions of the fixture itself.
chown -R 65534:65534 "$root"
profile='"access":{"rootless":true,"read":["/input"],"write":["/out"],"execute":["/bin"]}'
run() {
    su nobody -s /bin/sh -c "exec $conc run $root --config $work/config -- /bin/busybox sh /bin/test"
}
echo "{$profile}" > "$work/config"
cat > "$root/bin/test" <<'SH'
set -eu
[ "$(busybox cat /input/file)" = source ]
if busybox cat /private/file; then exit 1; fi
if (echo bad > /input/file); then exit 1; fi
if (echo bad > /private/other); then exit 1; fi
echo result > /out/file
if busybox wget -O - http://127.0.0.1:8080/; then exit 1; fi
SH
run
[ "$(cat "$root/input/file")" = source ]
[ "$(cat "$root/out/file")" = result ]
[ "$(stat -c %u "$root/out/file")" = 65534 ]
echo "{$profile,\"service\":{\"port\":8080}}" > "$work/config"
cat > "$root/bin/test" <<'SH'
set -eu
[ "$(busybox wget -O - -q http://127.0.0.1:8080/)" = ok ]
if busybox wget -O - http://127.0.0.1:8081/; then exit 1; fi
SH
run 2> "$work/denied" || { cat "$work/denied"; exit 1; }
grep -i 'permission denied' "$work/denied"
echo 'echo must-not-run > /out/bad' > "$root/bin/test"
echo '{"access":{"rootless":true,"read":["/missing"],"write":["/out"],"execute":["/bin"]}}' > "$work/config"
code=0
run || code=$?
[ "$code" = 125 ] && [ ! -e "$root/out/bad" ] || exit 1
echo 'rootless grants, private TCP and unsupported grant rejection: OK'
